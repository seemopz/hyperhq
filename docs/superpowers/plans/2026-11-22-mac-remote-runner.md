# macOS Remote Runner Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Agents with `run_on: <label>` run their `claude` CLI inside a macOS VM on the owner's Mac: a runner in the VM dials out to the front over HTTPS, takes jobs, runs each in a Seatbelt sandbox, and streams back; a `hyperhq mac` client sets the VM up and opens its screen.

**Architecture:** The server keeps scheduling, watchdog and outcome logic unchanged by running `supervise` over a `Process` seam: a local child, or a remote run whose stdout is fed by the events route and whose signals become control messages in the runner's poll answer. Paths a run sees are rendered for its `Place` (server or runner VM). The runner is a subcommand of the same binary (`hyperhq runner`), OS-neutral except for the sandbox; the Mac client is `hyperhq mac …` (macOS only).

**Tech Stack:** Rust (axum, rusqlite, tokio, reqwest 0.13 rustls – all present), macOS `sandbox-exec`, Tart, React 19 + vitest.

**Spec:** `docs/superpowers/specs/2026-11-20-mac-remote-runner-design.md`

## Global Constraints

- Runner token `ghq_rk_<slug>_<hex>`; only the hash is stored; valid only on `runner/*` routes. The front forwards it to the worker as `authorization: Runner <token>` (never `Bearer`, which the worker treats as a service key).
- Run tokens reach the front as `authorization: Run <token>` and are valid only on `GET mcp/tools` and `POST mcp/call`, which the front forwards to the worker's MCP socket (`cfg.worker_mcp_socket(slug)`). `internal` and `health` stay blocked.
- Pairing code: one-time, 15 min; the VM password goes to the vault as worker-only `RUNNER_PASSWORD_<LABEL>`.
- `runner/poll` long-poll ≤ 30 s; server: no poll for 60 s while the runner has a run → `StopReason::HostLost`, requeue without attempt; runner: no successful poll for 120 s → SIGTERM to the group, 10 s, SIGKILL, keep task folders, upload first on reconnect.
- Event batches ≤ 1 s; every request body below the front's 16 MiB limit.
- Protocol version: server accepts its own and the previous one.
- `max_runs` default 1; with "agents may sudo" forced to 1.
- An unsandboxed runner (`--no-sandbox`, test switch) gets jobs only when the worker runs with `dev = true`.
- VM paths: `~/hyperhq/{runner.toml,token,tasks/<task>,chats/<chat>,memory/<agent>,runs/<run>}`; binary `/usr/local/hyperhq/bin/hyperhq`; CLIs `/usr/local/hyperhq/cli/<version>/`.
- Company migrations from `033_runners.sql` on (claimed in the shared notes); shipped migrations are never edited.
- No new crates or npm packages. The job bundle is JSON (files base64); results and memory go up file by file (`PUT …/files/<path>`, chunked with `?offset=` below 16 MiB) – no tar.
- No silent fallback to "no sandbox"; Seatbelt profiles are rendered on the server.
- Code, comments, commits, docs in English; Conventional Commits; colours only via CSS variables in `web/src/styles.css`.
- Done per slice = `cargo test --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `pnpm test` (in `web/`) pass, `TODO.md` item 7 updated, PR open.

## Review Focus

1. A client sending `authorization: Run …` or `Runner …` to other paths, or a runner token on `mcp/*` or the normal API: refused at the front. → tests in Task 1.4 and S2a.
2. Events, exit or uploads for an unknown, finished or requeued run, or with another runner's token: 404, nothing written into another run. → S2b.
3. Upload paths with `..`, an absolute path, a link, or into `.claude/`: refused. → S2b.
4. A lost runner that comes back with its old run: the server already requeued it; late events and exit are refused, its results and memory uploads are still taken. → S2b and S3.
5. A pairing code used twice, after 15 min, or by two racing calls: exactly one token. → S2a.

---

## Slices

Each slice is one branch and one PR, in this order. Slices S1–S3 are proven by CI alone; S4–S6 have parts only `hq-ios` can prove (listed per slice, done only with the owner's go).

| Slice | Branch | What lands | Est. |
|---|---|---|---|
| S1 | `feat/runner-seams` | `Process` seam in `supervise`, `Place` path mapping, `mcp-stdio --url`, front opens `mcp/*` to run tokens. Behaviour unchanged for local runs. | 1 d |
| S2a | `feat/runner-records` | `runners` table, pairing, runner token through the front, `runner/poll` heartbeat and state, `run_on` in AGENT.md, scheduler waits with "waiting for runner <label>" (never claims yet). Inert. | 1 d |
| S2b | `feat/runner-remote-runs` | Claim, job bundle, events, exit, file uploads, stop/input as control messages, lost runner, `Crashed` without exit, task binding to runners, chats, version window, dev gate, folder-project refusal. Tested with a scripted runner client. | 2 d |
| S3 | `feat/runner-binary` | `hyperhq runner` (OS-neutral): poll loop, run dir, clone, spawn, stream, control, exit, uploads, 120 s rule, cleanup. E2E against the real front with `fake-claude` and `--no-sandbox`. | 1.5 d |
| S4 | `feat/runner-seatbelt` | `seatbelt_profile`, `sandbox-exec` launch, self-check, CLI version report, post-run process cleanup, briefing notes, macOS CI job, release asset + `HyperHQ Runner.app`. | 1.5 d |
| S5 | `feat/runner-sudo` | `request_sudo` MCP tool, approval, root helper (`hyperhq runner --root`, own token), "agents may sudo". | 1 d |
| S6 | `feat/mac-client` | `hyperhq mac setup|open|start|stop|pause|status|reset|upgrade|remove|sudo|password`, Softnet, privacy step. Tested against fake `tart`/`ssh`/`security` scripts. | 2.5 d |
| S7 | `feat/runners-page` | Runners page (add/pairing code, pause, revoke, sudo, show password, open screen), docs (`architecture.md`, `ops/README.md`, `manual.md`), TODO follow-ups. | 1 d |

Total ≈ 11.5 days plus the spike on `hq-ios`. Until S7, pairing on the real VM goes through the API (`POST runners`).

### Spec "Testing" checklist → slice

| Clause | Slice |
|---|---|
| profile rendering (order, own dirs writable, other runs and token denied, masks after allows) | S4 |
| path mapping for `Place::Runner` | S1 |
| `run_on` parsing and `grants_beyond` | S2a |
| runner token scopes, pairing code expiry | S2a |
| job bundle contents | S2b |
| a run streams, stops, uploads results | S2b (scripted), S3 (real runner) |
| a silent runner requeues without an attempt, the task waits for it | S2b, S3 |
| a reconnecting runner uploads before it takes work | S3 |
| a session without exit report on a healthy runner counts as `Crashed` | S2b |
| a runner one protocol version behind still runs, two behind waits | S2b |
| a missing CLI version waits | S4 (reported by runner; server side check in S2b) |
| a folder-project task is refused | S2b |
| a reviewer without `run_on` on a bound task runs on that runner | S2b |
| `request_sudo` approval returns the helper's output, a denied one the refusal | S5 |
| "agents may sudo" forces `max_runs` to 1 | S5 |
| front opens `mcp/*` to run tokens only | S1 |
| macOS CI: real profile test | S4 |

### Spike items → slice (need `hq-ios`, owner starts the VM)

| Spike (spec numbering) | Slice |
|---|---|
| 1 launcher LaunchAgent, grants hold for children and survive an update · 2 `screencapture`/System Events inside the profile · 3 iOS Simulator build and test in the Xcode image · 5 "bypass private window picker" prompt | S4 |
| 4 `tart suspend`/sleep with a run going · 6 `base` image APFS growth (optional: 32 GB pull) · 7 two VMs · 8 Softnet with Tailscale · 9 password change + reboot · 10 Screen Sharing into a headless VM | S6 |

---

## S1: Seams (`feat/runner-seams`) – detailed

### Task 1.1: `supervise` over a `Process`

**Files:**
- Modify: `crates/hyperhq/src/run/supervisor.rs`

**Interfaces:**
- Produces:
  - `pub struct Exit { pub code: Option<i32>, pub signal: Option<i32> }`
  - `pub struct Process { pub pid: Option<u32>, pub stdin: Box<dyn AsyncWrite + Send + Unpin>, pub stdout: Box<dyn AsyncRead + Send + Unpin>, pub stderr: Box<dyn AsyncRead + Send + Unpin>, pub signal: Box<dyn Fn(Signal) + Send + Sync>, pub exit: Pin<Box<dyn Future<Output = std::io::Result<Exit>> + Send>> }`
  - `pub fn spawn_local(adapter: &dyn RuntimeAdapter, spec: &RunSpec) -> anyhow::Result<Process>` – today's command building, bwrap wrap and spawn; `signal` = `killpg(pgid, sig)`, `exit` owns the `Child` (`kill_on_drop` stays).
  - `pub async fn supervise_process(p: Process, briefing: Vec<u8>, t: Timeouts, stop_rx, input: Option<mpsc::Receiver<Vec<u8>>>, on_start: impl FnOnce(u32) + Send, on_event: impl FnMut(u64, &[u8], &StreamEvent) + Send) -> anyhow::Result<RunReport>` – the current loop; `on_start` gets `p.pid.unwrap_or(0)`; the final "kill leftovers" is `(p.signal)(SIGKILL)`.
  - `supervise` and `supervise_with_input` keep their signatures: `spawn_local` + `supervise_process`.

- [ ] **Step 1: Write failing tests** in `supervisor.rs` tests:
  - `a_scripted_process_is_supervised_like_a_child`: build a `Process` from `tokio::io::duplex` pipes and a `oneshot` exit; write an `assistant` line and a success `result` line, then send `Exit { code: Some(0), signal: None }` → `report.result.is_some()`, `report.exit_code == Some(0)`, `on_event` saw 2 lines, the briefing bytes arrived on the stdin pipe.
  - `a_stop_on_a_scripted_process_escalates_through_its_signal_fn`: `signal` pushes into an `Arc<Mutex<Vec<Signal>>>`; `sigint_grace`/`sigterm_grace` 50 ms; send `Some(StopReason::User)` on `stop_rx`, keep exit pending 200 ms, then exit → recorded signals start with `[SIGINT, SIGTERM, SIGKILL]`, `report.stop == Some(StopReason::User)`.
- [ ] **Step 2: Run** `cargo test -p hyperhq supervisor::` → FAIL (`Process` missing).
- [ ] **Step 3: Implement** the items above; no behaviour change for local runs.
- [ ] **Step 4: Run** `cargo test -p hyperhq supervisor:: && cargo test -p hyperhq scheduler::` → PASS (existing tests unchanged).
- [ ] **Step 5: Commit** `refactor(run): supervise any process, not only a local child`

### Task 1.2: `Place`: paths as the run sees them

**Files:**
- Create: `crates/hyperhq/src/worker/place.rs`
- Modify: `crates/hyperhq/src/worker/mod.rs` (`pub mod place;`), `crates/hyperhq/src/worker/scheduler.rs` (`process_setup`, `write_mcp_config`, `execute`), `crates/hyperhq/src/worker/chat.rs` (`start_chat`)

**Interfaces:**
- Produces:
  - `pub struct Place { dirs: Vec<(PathBuf, PathBuf)>, runner: bool }`
  - `impl Place { pub fn local() -> Place; pub fn runner(home: &Path) -> Place; pub fn dir(self, local: &Path, rel: &str) -> Place /* maps local → home/hyperhq/rel */; pub fn see(&self, p: &Path) -> PathBuf /* longest matching local prefix; unmapped paths unchanged */; pub fn is_runner(&self) -> bool }`
  - `pub const RUNNER_EXE: &str = "/usr/local/hyperhq/bin/hyperhq";` and `pub const SERVER_PLACEHOLDER: &str = "@SERVER@";` (the runner substitutes its server URL)
  - `process_setup(&self, run_id, agent_id, place: &Place)` and `write_mcp_config(&self, setup, run_id, agent_id, task_id, place: &Place)`: every path written into `settings.json`, the prompt note, env (`CLAUDE_CONFIG_DIR`, `HOME`, `HYPERHQ_SSH_CONFIG`…) and `mcp.json` goes through `place.see`; files are still written to the server's private dir. For a runner place: `CLAUDE_CONFIG_DIR`/`HOME` are set even without bwrap; the `hyperhq` MCP server is `RUNNER_EXE mcp-stdio --url @SERVER@/api/company/mcp --token-file <seen private>/token`; `stdio` connectors are dropped and named in the `connector_missing` inbox item.
  - All current callers pass `&Place::local()`.

- [ ] **Step 1: Write failing tests**
  - `place.rs`: `see_maps_each_dir_and_keeps_the_rest`: `Place::runner("/Users/admin").dir("/d/run-secrets/r1", "runs/r1").dir("/d/agents/a1/memory", "memory/a1")` → `see("/d/run-secrets/r1/secrets/X") == "/Users/admin/hyperhq/runs/r1/secrets/X"`, `see("/d/agents/a1/memory") == "/Users/admin/hyperhq/memory/a1"`, `see("/usr/bin/git")` unchanged; `Place::local().see(p) == p`; a longer local prefix wins over a shorter one.
  - `scheduler.rs`: `process_setup_for_a_runner_names_runner_paths`: with a vault, an agent with one secret and one skill → `settings.json`'s `autoMemoryDirectory` is the runner memory path, the prompt note names `/Users/admin/hyperhq/runs/<run>/secrets`, env `HOME`/`CLAUDE_CONFIG_DIR` under the runner run dir, the secret file exists under the **server** private dir.
  - `scheduler.rs`: `a_runner_mcp_config_uses_the_url_bridge_and_drops_stdio_connectors`: agent with one `stdio` and one `http` connector → `mcp.json` has `hyperhq.command == RUNNER_EXE`, args contain `--url` `@SERVER@/api/company/mcp`; the `stdio` connector is absent, the `http` one present; an open `connector_missing` inbox item names the stdio connector.
- [ ] **Step 2: Run** `cargo test -p hyperhq place:: scheduler::process_setup_for scheduler::a_runner_mcp` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p hyperhq` → PASS.
- [ ] **Step 5: Commit** `refactor(worker): render run paths for the place the run executes`

### Task 1.3: `mcp-stdio --url`

**Files:**
- Modify: `crates/hyperhq/src/main.rs` (`Cmd::McpStdio`), `crates/hyperhq/src/mcp_stdio.rs`

**Interfaces:**
- Produces:
  - `Cmd::McpStdio { #[arg(long, conflicts_with = "url", required_unless_present = "url")] socket: Option<PathBuf>, #[arg(long)] url: Option<String>, #[arg(long)] token_file: PathBuf }`
  - `pub enum Target { Socket(PathBuf), Url(String) }`; `pub async fn run(target: Target, token_file: &Path) -> anyhow::Result<()>`; `handle` takes `&Transport` (an enum over `uds::Client` and `reqwest::Client` + base URL) and sends the same `authorization: Run <token>` header to `<base>/tools` and `<base>/call`.

- [ ] **Step 1: Write failing test** in `mcp_stdio.rs`: `url_transport_sends_run_token_to_tools`: an axum server on `127.0.0.1:0` with `GET /api/company/mcp/tools` that echoes the `authorization` header in a tool name; `handle(&Transport::Url(...), "tok", r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)` → the response lists a tool named `Run tok`.
- [ ] **Step 2: Run** `cargo test -p hyperhq mcp_stdio::` → FAIL.
- [ ] **Step 3: Implement** with the existing `reqwest` (10 s connect timeout, 300 s request timeout: `mcp/call` may wait on long tools).
- [ ] **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(mcp): stdio bridge over HTTPS`

### Task 1.4: The front opens `mcp/*` to run tokens

**Files:**
- Modify: `crates/hyperhq/src/front.rs` (`authenticate`, `Caller`, `identity_headers`, `proxy`)
- Test: `crates/hyperhq/tests/e2e.rs`

**Interfaces:**
- Produces: `Caller::Run(String)`: `authorization: Run <token>` (hex only, else 401). In `proxy`: a `Run` caller is allowed only for `GET mcp/tools` and `POST mcp/call` and goes to `Client::new(cfg.worker_mcp_socket(slug))` with `authorization: Run <token>`; every other path → 404. Users and service keys on `mcp/*` → 404 as today.

- [ ] **Step 1: Write failing e2e test** `mcp_over_the_front_takes_run_tokens_only`: start a run whose fake-claude scenario keeps running (the one `user_stop_interrupts_with_sigint` uses); wait for `running`; read the token file from `run_dir` (the run's private dir); spawn `hyperhq mcp-stdio --url http://127.0.0.1:<port>/api/company/mcp --token-file <file>`, write a `tools/list` line → the answer lists `create_subtask`. Then: `GET /api/company/mcp/tools` with the session cookie → 404; with `authorization: Run <token>` on `GET /api/company/tasks` → 404; with `authorization: Run deadbeef` on `mcp/tools` → 401 from the worker; `GET /api/company/health` → 404.
- [ ] **Step 2: Run** `cargo test -p hyperhq --test e2e mcp_over_the_front` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`, `cargo fmt --all --check`, clippy, `pnpm test` → PASS.
- [ ] **Step 5: Commit** `feat(front): run tokens reach the MCP tools over HTTPS`; update `TODO.md` item 7 ("S1 seams done, PR #…"); open the PR after the owner's OK to push.

---

## S2a: Runner records (`feat/runner-records`) – detailed

Stacked on S1 (`feat/runner-seams`) while #113 is open. Inert: no run starts on a runner yet.

Decisions (rulings, also in the ledger):
- A runner mirrors a host: a unique `name` (`hosts::valid_label`) plus `labels`; the name counts as a label. Two runners may share a label (spec "two runners with one label"). The VM password is the worker-only secret `RUNNER_PASSWORD_<NAME>`.
- The pairing code is a credential of its own, `ghq_rp_<slug>_<hex>`, sent as `Bearer` like the token. The front treats both prefixes as `Caller::Runner`, so no route goes unauthenticated.
- Removing a runner deletes it (like hosts); there is no `revoked_ms`. `may_sudo` comes with S5 (migration 034).
- `runner/poll` answers at once in S2a (`{"jobs": [], "control": []}`); the ≤ 30 s long-poll arrives with jobs in S2b.

### Task 2a.1: Runners table and module

**Files:** Create `crates/hyperhq/src/db/migrations/company/033_runners.sql`, `crates/hyperhq/src/worker/runners.rs`. Modify `db/mod.rs` (append), `worker/mod.rs`, `worker/secrets.rs` (`worker_only`).

**Interfaces – produces:**
- `033_runners.sql`: `runners(name TEXT PRIMARY KEY, labels TEXT NOT NULL DEFAULT '[]', max_runs INTEGER NOT NULL DEFAULT 1, paused INTEGER NOT NULL DEFAULT 0, token_hash TEXT UNIQUE, code_hash TEXT UNIQUE, code_expires_ms INTEGER, state TEXT, last_poll_ms INTEGER, created_ms INTEGER NOT NULL)`; `task_runners(task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE, runner TEXT NOT NULL)` (used from S2b).
- `pub const PROTOCOL: u32 = 1;` `pub const CODE_TTL_MS: i64 = 15 * 60_000;` `pub const ONLINE_MS: i64 = 60_000;`
- `pub struct Runner { name, labels: Vec<String>, max_runs: u32, paused: bool, state: Option<Value>, last_poll_ms: Option<i64>, paired: bool }` (Serialize); `impl Runner { fn has_label(&self, l) -> bool; fn online(&self, now) -> bool }`
- `pub struct Settings { labels: Vec<String>, max_runs: u32, paused: bool }` (Deserialize, defaults; `deny_unknown_fields`); `pub fn validate(name: &str, s: &Settings) -> anyhow::Result<()>`
- `pub fn create(c, name, &Settings, slug) -> anyhow::Result<String /*code*/>`; `pub fn new_code(c, name, slug) -> anyhow::Result<String>`; `pub fn set(c, name, &Settings) -> anyhow::Result<bool>`; `pub fn get / list`; `pub fn delete(c, name, who) -> anyhow::Result<bool>` (also the password secret and `task_runners` rows)
- `pub fn pair(c, vault: &Vault, code: &str, password: &str, slug, now) -> anyhow::Result<Option<(String /*name*/, String /*token*/)>>`: one `UPDATE … SET token_hash=?, code_hash=NULL, code_expires_ms=NULL WHERE code_hash=? AND code_expires_ms>? RETURNING name`, then the password into the vault. A new token replaces the old one.
- `pub fn by_token(c, token) -> anyhow::Result<Option<String /*name*/>>`; `pub fn record_poll(c, name, state: &Value, now) -> anyhow::Result<()>`
- `pub fn password_secret(name) -> String` = `"RUNNER_PASSWORD_" + upper(name with '-' → '_')`; `is_password_secret`; `worker_only` true for it.

- [ ] **Step 1: Failing tests** in `runners.rs`: `validate_names_labels_and_max_runs` (`"Mac"`, `""`, label `"x_y"`, `max_runs: 0` → Err; `"mac-air"` + `["xcode"]` → Ok); `create_pair_once_within_the_ttl` (code starts `ghq_rp_lab_`; `pair` with it → token `ghq_rk_lab_…`, `by_token` → name, password secret readable and `worker_only`; the same code again → None; a second code after `CODE_TTL_MS + 1` → None; a new code pairs again and the old token stops working); `record_poll_and_online` (`online` false before a poll, true at `now`, false at `now + ONLINE_MS + 1`); `delete_removes_secret_and_bindings`.
- [ ] **Step 2: Run** `cargo test -p hyperhq --lib runners::` → FAIL (module missing).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** → PASS. **Step 5: Commit** `feat(runner): runners table, pairing codes and tokens`

### Task 2a.2: Worker routes

**Files:** Modify `crates/hyperhq/src/worker/api.rs` (routes, handlers next to the hosts ones, tests), `worker/runners.rs` (`RunnerCaller`).

**Interfaces – produces:**
- `pub struct RunnerCaller { pub name: String }`: extractor for `authorization: Runner ghq_rk_…` (401 otherwise).
- Admin (Actor, `ManageCompany` to change, company-visible to list): `GET /runners` (`Runner` + `online`), `POST /runners {name, labels, max_runs, paused}` → `201 {"code"}` (409 if it exists), `PATCH /runners/{name}` (Settings), `POST /runners/{name}/code` → `{"code"}`, `DELETE /runners/{name}`; each change audited (`runner.set|code|delete`).
- Runner side: `POST /runner/pair {password}` with `authorization: Runner ghq_rp_…` → `{"name", "token"}` (401 on a bad, used or expired code; 400 on an empty password); `POST /runner/poll {protocol, os, cli_versions, sandbox, vm_ip, home, free_disk_mb, runs}` (RunnerCaller) → records it, `{"jobs": [], "control": []}`.

- [ ] **Step 1: Failing tests** in `api.rs` tests: `runners_admin_only_and_audited` (member → 403 on POST; admin POST → 201 with code; again → 409; member GET lists without code; PATCH paused; DELETE → 204, list empty); `runner_pairs_and_polls_with_its_token_only` (pair with code → token; poll with token → 200 and `GET /runners` shows `online` and the reported `vm_ip`; poll with the code → 401; pair again with the same code → 401; a runner token on `GET /tasks` → 401; a session on `POST /runner/poll` → 401).
- [ ] **Step 2–4: Run** `cargo test -p hyperhq --lib api::tests::runner` → FAIL, implement, PASS. **Step 5: Commit** `feat(runner): admin and runner routes`

### Task 2a.3: The front passes runner credentials

**Files:** Modify `crates/hyperhq/src/front.rs`; test in `crates/hyperhq/tests/e2e.rs`.

**Interfaces – produces:** `Caller::Runner(String)` for `Bearer ghq_rk_<slug>_…` and `Bearer ghq_rp_<slug>_…`; forwarded as `authorization: Runner <token>`; allowed only when the first path segment is `runner`; any other caller on `runner/*` → 404.

- [ ] **Step 1: Failing e2e test** `a_runner_pairs_and_polls_through_the_front`: admin `POST /runners` → code; `POST /api/company/runner/pair` with `Bearer <code>` → token; `POST …/runner/poll` with `Bearer <token>` → 200; that token on `GET …/tasks` → 404; on `…/mcp/tools` → 404; the session cookie on `…/runner/poll` → 404; `Bearer ghq_rk_other_x` → 401.
- [ ] **Step 2–4:** FAIL → implement → PASS. **Step 5: Commit** `feat(front): runner credentials reach the runner routes only`

### Task 2a.4: `run_on` and the waiting reason

**Files:** Modify `worker/agents.rs`, `worker/scheduler.rs` (`tick`), `worker/chat.rs` (`chat_send`), `worker/api.rs` (`waiting_for_hosts` callers), `web/src/api.ts`, `web/src/views/Dashboard.tsx`, `web/src/views/Task.tsx`, `web/src/views/Dashboard.test.ts`.

**Interfaces – produces:** `Front.run_on: Option<String>`; validation (`hosts::valid_label`, not together with `hosts`); `grants_beyond` true for a `run_on` the editor lacks and the agent did not have; queued runs of such an agent stay queued (`tick` skips them); `chat_send` → `ChatError::Refused("… runs on runner <label>, which is not available yet")`; queued runs in `GET /tasks/{id}/runs` and the dashboard carry `waiting_for_runner: "<label>"`, shown as "waiting for runner <label>".

- [ ] **Step 1: Failing tests:** `agents.rs` `run_on_parses_validates_and_is_guarded` (parse `run_on: mac`; `run_on: Mac` → Err; with `hosts: [x]` → Err; `grants_beyond` true for a lead without it, false when the agent had it); `scheduler.rs` `a_run_on_agent_waits_and_never_starts_here` (enqueue, tick twice → run still `queued`, no `.fake-claude` record); `api.rs` `queued_run_says_which_runner_it_waits_for`; `chat.rs`/scheduler `chat_refused_for_a_run_on_agent`; `Dashboard.test.ts` reason text "waiting for runner mac".
- [ ] **Step 2–4:** FAIL → implement → PASS. **Step 5: Commit** `feat(runner): run_on waits for a runner`

## S2b: Remote runs (`feat/runner-remote-runs`) – detailed

Stacked on S2a. After it a scripted client can do everything the runner binary (S3) will do.

Decisions:
- `worker/remote.rs` holds the in-memory side: which run went to which runner (`claim`, `max_runs`, least busy, a bound task's runner only), each runner's outbox (job ids, control messages, a `Notify` for the long-poll) and every live remote run (`Process` pipes, exit sender, fetched, lost).
- A remote `Process`: stdout is a `tokio::io::duplex` the events route writes into; stdin is read by a task that turns every chunk (briefing, chat input) into `{"run", "input": <base64>}`; `signal` queues `{"run", "signal": "INT"|"TERM"|"KILL"}` and, once the runner is lost, resolves the exit at once (the stop reason `HostLost` is already set by then); exit comes from the exit route with the stderr tail.
- Migration `034_run_runner.sql`: `runs.runner` (which runner a run went to; uploads and late reports are checked against it). Sudo takes 035.
- Job (JSON from `GET runner/jobs/{run}`): `{run, kind, args, env, workdir, files: {rel: base64}, dirs: [rel], task: {id, repo: {url, branch} | null}, memory: {files}}`. `files` are the server's private dir (prompt, settings, mcp.json with `@SERVER@`, token, secrets, skills); paths in `args`, `env` and files are runner paths (`Place`). `args` are the CLI's arguments; the runner picks the program (S3: its configured CLI; S4: the pinned version). `PATH` is the runner's own.
- Results and memory go up before the exit report: `PUT runner/runs/{run}/files/{results|memory}/{*path}?offset=` (0 = new file, else append at exactly the current length), allowed for runs with `runs.runner` = caller, also after the run ended (a reconnecting runner).
- Usable runner: paired, not paused, polled within `ONLINE_MS`, reported `home`, protocol in window (own or previous), sandbox self-check ok or the worker runs with `dev = true`. The CLI version check moves to S4 (the worker learns only the CLI's path today).
- Lost: `tick` finds runners with live runs that have not polled for `ONLINE_MS` → `StopReason::HostLost`. A poll whose `runs` lacks a fetched live run → that run's exit resolves without a report (`Crashed`). A poll naming a run the server does not run → `KILL` for it.

### Task 2b.1: Runner board and usable
Files: create `worker/remote.rs`, `033…`→ add `034_run_runner.sql`; modify `runners.rs` (`usable(&Runner, now, allow_unsandboxed) -> Result<(), String>`, `in_window(reported: u32) -> bool`).
Tests (`remote.rs`, `runners.rs`): `claim_respects_label_bound_max_runs_and_usable`; `in_window_takes_own_and_previous_only`; `usable_says_why_not` (unpaired, paused, offline, no home, sandbox off without dev, protocol too old).
Commit `feat(runner): runner board and usability`

### Task 2b.2: Remote process and runner routes
Files: `remote.rs` (`start_remote`, `take`, `bundle`, `events`, `exit`), `api.rs` (poll long-poll ≤ 30 s with `wait_ms`, bundle, events, exit routes).
Tests (`api.rs`, scripted runner): `a_remote_process_streams_and_exits` (supervise_process over `start_remote`; events posted → `on_event`; exit → report); `signals_and_input_reach_the_runner_as_control`; `another_runners_token_gets_404_for_a_run`; `events_after_exit_are_refused`.
Commit `feat(runner): remote runs over the runner routes`

### Task 2b.3: Dispatch from the scheduler
Files: `scheduler.rs` (`tick` claims a runner for `run_on` agents and for any run of a task bound to a runner; `execute` builds the job with `Place::runner`, maps `RunSpec` paths, skips `Layout::prepare`'s clone, refuses folder projects), `chat.rs` unchanged here.
Tests (`scheduler.rs`, scripted runner via the board): `a_run_on_task_run_goes_to_its_runner_and_succeeds`; `bundle_has_runner_paths_and_no_server_paths`; `a_reviewer_without_run_on_follows_the_bound_task`; `a_folder_project_task_is_refused_on_a_runner`; `an_unsandboxed_runner_gets_nothing_without_dev`; `queued_run_on_a_closed_task_finishes_stopped`.
Commit `feat(runner): the scheduler sends runs to runners`

### Task 2b.4: Uploads
Files: `api.rs` (`PUT …/files/…`), `remote.rs` (`safe_rel(path) -> Option<PathBuf>`).
Tests: `results_and_memory_upload_in_parts`; `upload_paths_are_checked` (`..`, absolute, `.claude`, a link already in place, another runner's run → refused).
Commit `feat(runner): results and memory uploads`

### Task 2b.5: Lost, crashed, restarted
Files: `scheduler.rs` (`tick` loss check), `remote.rs` (`lose`, `reported`).
Tests: `a_silent_runner_requeues_without_an_attempt_and_the_task_waits`; `a_run_missing_from_a_healthy_poll_is_crashed`; `an_unknown_run_in_a_poll_gets_killed`.
Commit `fix(runner): lost and crashed remote runs`

### Task 2b.6: Chats on a runner
Files: `chat.rs` (`chat_send` claims a runner for `run_on`; `start_chat` launches remotely; chat dir `chats/<chat>`).
Test: `a_chat_runs_on_the_runner_and_gets_input`.
Commit `feat(runner): chats on a runner`

### Task 2b.7: Review leftovers from S1/S2a
Run tokens through the front only for runner runs (`runs.runner` set; the front adds `x-hyperhq-via-front`), run tokens exactly 64 hex, `RUNNER_PASSWORD_*` refused for gates and `PUT/DELETE /secrets`, `waiting_for_runner` names why (unknown/offline/paused), poll body bounded and `protocol` checked. Tests for each next to the existing ones.
Commit `fix(runner): S1/S2a review leftovers`

## S3: Runner binary (`feat/runner-binary`) – outline

Contract from S2b (the server relies on it):
- A job id stays in every poll answer until `POST runner/jobs/{run}` fetched it; a fetched job not run (already running) is ignored.
- Apply control messages before taking new jobs from the same answer (a KILL for an old run comes with its requeued job).
- List a run in `runs` of every poll from the fetch until its exit report was answered 204; one poll without it is tolerated, two crash it.
- `{"run", "input"}` goes to the CLI's stdin, `{"run", "eof": true}` closes it; `signal` INT/TERM/KILL goes to the run's process group.
- Upload results and memory before the exit report.
- Deferred from the S2b review: upload size cap, indexing results that arrive after the run finished, outbox of deleted runners, a reused runner name inheriting old runs' uploads, a test for late events/exit after a requeue.

- `hyperhq runner [--config ~/hyperhq/runner.toml] [--no-sandbox]` in `crates/hyperhq/src/runner/` (`mod.rs` loop, `job.rs` run dir + clone + spawn, `upload.rs`).
- Startup: delete leftover `runs/*`; upload pending results/memory of task folders marked `pending-upload`; then poll.
- Per job: write files 0600 in a 0700 run dir, substitute `@SERVER@`, clone `repo.url` at `task/<id>` with `GITHUB_TOKEN` for `https://github.com/…`, spawn in a new process group, post events in ≤ 1 s batches, apply control messages, post exit, upload `results/` and memory, delete the run dir.
- 120 s without a successful poll → stop runs (SIGTERM, 10 s, SIGKILL), mark their folders `pending-upload`.
- E2E tests (`tests/e2e.rs`, `Stack` + `hyperhq runner --no-sandbox` + `fake-claude`, `dev = true`): run streams and its result file arrives in the task's `results/`; Stop button stops it; a `SIGSTOP`ped runner → run requeued without attempt, task waits; after `SIGCONT` the runner uploads before it takes work; without `dev` an unsandboxed runner gets no job.

## S4a: Seatbelt (`feat/runner-seatbelt`) – detailed

Ruling: S4 is split. S4a is what this Mac and CI can prove. S4b (`HyperHQ Runner.app` launcher, ending the run's leftover `admin` processes, the macOS release asset) waits for the spike on `hq-ios` (spike items 1, 2, 5), because the launcher's design depends on how macOS ties the privacy grants to it.

- `run/sandbox.rs`: `pub struct MacPaths { home, run_dir, work_dir /*task or chat folder*/, workdir, memory_dir, rw_paths: Vec<PathBuf> }` and `pub fn seatbelt_profile(m: &MacPaths) -> String` in the spec's rule order. `TMP`/`CACHE` come as `(param …)`. Writable toolchain folders: `~/.cargo`, `~/.rustup`, `~/.npm`, `~/Library/pnpm`, `~/.cache`, `~/.local/share/mise`; `/opt/homebrew` is read-only for runs (owner, 2026-11-29). Paths are quoted and escaped.
- Server (`remote_job`): adds `profile.sb` to the run's files. The env gets `TMPDIR` and `CLAUDE_CODE_TMPDIR` = `<run>/tmp`, plus `XCODE_XCCONFIG_FILE` = `<run>/xcode.xcconfig` with `ENABLE_USER_SCRIPT_SANDBOXING = NO`. The job gets `cli_version`, the pinned version, which the worker reads from the CLI path (`…/<version>/bin/claude`, `RuntimeAdapter::version`).
- Runner: without `--no-sandbox`, a self-check runs at start. It renders a profile for two temporary folders, then checks that writing inside works and writing into the other one is refused. Every CLI runs as `sandbox-exec -f <run>/profile.sb -D TMP=… -D CACHE=… <cli> <args>`. Before the run, `.claude` in the task folder and the workdir becomes an empty folder. The CLI is `/usr/local/hyperhq/cli/<cli_version>/bin/claude` unless `claude` is set in `runner.toml`. The poll reports `sandbox {ok, detail}`, `cli_versions` and `cli_fixed`.
- Usable (`runners::usable`): a runner without the pinned CLI version, and not using a fixed `claude`, waits with "runner X lacks CLI <v>: hyperhq mac upgrade".
- Briefing for runner runs: the Xcode note (`swift build|test --disable-sandbox`; Xcode's own sandboxes are off) and the screen note (`open`, `screencapture`, `osascript`/System Events).
- CI: a `macos` job runs `cargo test -p hyperhq --test runner` and `sandbox::` (real `sandbox-exec`).
- Tests:
  - Linux: `seatbelt_profile_orders_denies_and_allows` (own folders writable after the deny; other runs, token and `.ssh` denied; masks after the allows; signals only same-sandbox)
  - Linux: `usable_waits_for_the_pinned_cli`
  - macOS only, real `sandbox-exec`: `the_profile_lets_a_run_write_its_folders_only` (unit)
  - macOS only, e2e: `a_sandboxed_runner_runs_and_refuses_escapes` (the run succeeds; a `fake-claude` write to `../../token` fails, and the token stays as it was)

## S4b-1: Fixes from the spike (`fix/runner-after-spike`) – detailed

Results: `docs/spikes/mac-runner-vm.md`. The owner approved all four proposals on 2026-11-29:
drop the signal rule, build a click command as its own slice, move the guest daemon in S6, and
clean up selectively. S4b is now two PRs: these fixes first, then the launcher, cleanup and release
(S4b-2).

### Task 4b1.1: Profile
`run/sandbox.rs`: after the deny block, `(allow file-read-metadata …)` with `(literal …)` for the
four parent folders; both signal rules go. The runner's self-check also runs `cd <own folder> &&
/bin/pwd -P`.
- Linux: the metadata rule sits between the deny and the allow for the run's own folders, only as
  `literal`; no rule mentions `signal`.
- macOS, real `sandbox-exec`: `cd` and `realpath` work in the task folder; listing `tasks/` and
  stat-ing another task stay refused; a sandboxed `kill` ends a helper started outside the sandbox.
- Commit `fix(runner): let runs resolve their own folder and end processes`
- From the review: only SIGKILL leaves the sandbox; `pids/`, `clones/`, `runner.lock` and Cargo's
  login files are closed, and `~/.cargo` cannot be moved.

### Task 4b1.2: No shims and no PATH lookups outside the sandbox
- `runner/job.rs`: `fn developer_git(link: &Path, tools: &Path) -> anyhow::Result<PathBuf>` returns `<developer
  dir>/usr/bin/git`. The developer dir is the target of `/var/db/xcode_select_link`, else
  `/Library/Developer/CommandLineTools`. On macOS there is no fallback to the `/usr/bin/git` shim:
  without a git the run fails to prepare. Other systems use `/usr/bin/git`.
- `darwin_dirs()` calls `/usr/bin/getconf`.
- Test: `git_is_never_the_xcrun_shim` (link target used, missing link, link to a folder without git).
- Commit `fix(runner): call git and getconf by path, not through xcrun`
- From the review: the clone is made in `clones/<run>` and moved into the task folder in one step
  (`move_into`, which follows no link); `claude` in `runner.toml` must be an absolute path.

### Task 4b1.3: PATH and caches of runs
- `runner.toml` gets an optional `path`: the PATH for runs. Default:
  `/opt/homebrew/opt/node@24/bin`, `/opt/homebrew/{bin,sbin}`, `/usr/local/bin`, the system
  folders, then `~/.cargo/bin` and `~/Library/pnpm`, which runs can write. The runner's own PATH never reaches a run.
- `remote_job` sets `CARGO_HOME`, `RUSTUP_HOME`, `npm_config_cache` and `PNPM_HOME` below the real home.
- Tests: `a_run_on_task_run…` checks the four variables; an e2e checks that a run gets `path`, not
  the runner's PATH.
- Commit `fix(runner): give runs their own PATH and the shared caches`

### Task 4b1.4: One runner, and no CLI outlives it unwatched
- `run()` takes an exclusive `flock` on `~/hyperhq/runner.lock` before it touches anything. If it
  is taken, the runner exits with "another runner is already running".
- `~/hyperhq/pids/<run>` (0600 in 0700, not writable for runs) holds the CLI's process group and its
  leader's start time (`/bin/ps -o lstart=`, `LC_ALL=C`, `TZ=UTC`). At startup, and before `runs/` is wiped,
  the runner kills each recorded group whose leader still has that start time (so a reused pid is
  left alone), then removes the file. After a normal run the file is removed as well.
- E2e tests: `a_second_runner_refuses_to_start_and_leaves_the_first_alone`,
  `a_killed_runner_leaves_no_cli_running_after_its_restart` (SIGKILL the runner during
  `results_then_hang`, start it again, the CLI's pid is gone). Unit test:
  `a_recorded_group_with_another_start_time_is_left_alone`.
- Commit `fix(runner): one runner per machine, leftover CLIs end at its start`

### Task 4b1.5: What agents are told
`MAC_NOTE` covers `open`, `screencapture` and that clicking and typing do not work yet (System
Events fails in the sandbox). `brew install` and a plain `npm install -g` fail; use `npx` or
`npm install -g --prefix "$HOME/.npm-global"`. Commit `fix(runner): tell agents what works on the Mac`

## S4b-2: Launcher, cleanup and release (`feat/runner-launcher`) – detailed, after S4b-1

Branched from `fix/runner-after-spike`. Not pushed before S4b-1 is merged.

**Rules for this slice**
- **Nothing here may touch a developer's own Mac.** `cargo test` starts real runners under the
  developer's user, one of them sandboxed. So the cleanup, including the simulator shutdown, runs
  only with `cleanup = true` in `runner.toml`. The default is off, no test sets it there, and only
  `hyperhq mac setup` (S6) writes it. Tests of the whole cleanup use a made-up process list that
  names only launchd, the test itself and processes it started.
- **Processes come from `hyperhq-procs`** (`mac/procs`, Swift): it asks the kernel for every process
  (pid, parent, uid, start time, real path), also root's, and prints JSON. `unsafe` stays forbidden
  in Rust, so it cannot make these calls itself. The first version used `ps` and `lsof`; the review
  switched it off in three ways: a newline in a program's name adds a row to `ps`, a file mapped
  over a program's first page comes first in `lsof`, and SIGKILL ends either tool. `hyperhq-procs`
  gave the right path in the first two cases and for a faked argv[0].
- **Every tool can be killed** (also setuid ones; tried with `top`), so a cleanup that did not
  finish never counts as done (4b2.3).
- Stop times are nested: the runner is done after at most 15 s, the launcher kills it after 20 s,
  and the LaunchAgent has `ExitTimeOut` 30.

### Task 4b2.1: The runner stops cleanly
- `hyperhq runner --launcher-pid <pid>`: a stop begins on SIGTERM or SIGINT, or when the runner's
  parent is no longer `<pid>` (checked every second).
- A stop takes no new jobs, sends SIGTERM to every run's group and SIGKILL after 5 s, uploads and
  reports as usual, and exits 0 after at most 15 s in total. There is no cleanup during a stop.
- A run ended this way reports `"runner_stopped": true` (default false). It arrives as a field of
  `Exit`, and `supervise` sets `StopReason::HostLost` if no stop was under way or waiting to be
  seen. The flag says whether the runner was stopping when the CLI ended (or before it started).
  So the run is requeued without an attempt. Without this, a clean stop counts as a crash (the run is missing in
  two polls). A separate stop message could lose the race against the exit in `supervise`. If the
  server cannot be reached within the 15 s, the run still ends as a crash or, after 60 s, as lost.
- **No silent loop** (review): a run could stop its runner each time and be requeued without limit.
  After three interruptions in a row because a runner or SSH host went away, the run waits 1, 2,
  4 … minutes (at most an hour), and every third interruption in a row files an inbox item. The
  task is not blocked.
- Tests: the exit field gives `HostLost` and keeps the attempt, but a run with a success result
  stays a success; e2e `a_stopped_runner_ends_its_cli_and_its_run_is_requeued` and
  `a_runner_whose_launcher_is_gone_stops`.
- Commit `feat(runner): stop cleanly and end with the launcher`

### Task 4b2.2: Launcher app
- `mac/launcher/`: `main.swift`, `Info.plist` (own version, independent of HyperHQ's),
  `dev.hyperhq.runner.plist` and `build.sh`, which builds and ad-hoc signs the app into a given
  folder.
- It starts `/usr/local/hyperhq/bin/hyperhq runner --launcher-pid <own pid>` as a child (never
  exec), waits 2 s and starts it again when it exits. On SIGTERM it passes the signal on, waits up
  to 20 s, then sends SIGKILL and exits. Only a test build (`-D TEST_CHILD`) takes another child path.
- `--status` prints both grants. `--request screen|accessibility` asks for exactly one. Nothing
  asks on a normal start. **Started from a shell, `--status` reports the grants of the app the
  shell belongs to** (seen on the developer's Mac: `screen` was true for a new build that never had
  the grant). So S6 has to start it through macOS, for example with `open -W -n --stdout <file>
  --args --status`, and the same for `--request`. Check that on the VM.
- The child gets a fixed environment (`HOME`, `USER`, `LOGNAME` from the user database and the
  system `PATH`). The app is signed with the hardened runtime and the Apple events entitlement.
  Before that, another `HOME` reached the runner, and a library named in `DYLD_INSERT_LIBRARIES`
  was loaded into the launcher (both tried on a test build).
- LaunchAgent: `KeepAlive`, `LimitLoadToSessionType` Aqua, `ProcessType` Interactive, `ExitTimeOut` 30.
- Tests (macOS only, with a test build in a temp folder and a shell script as the child): the child
  is restarted, SIGTERM reaches it, one that ignores SIGTERM is killed, its environment is the
  fixed one, and a planted library is not loaded. `plutil -lint` checks the plists.
- `ci.yml`: add `mac/` to the `macos` filter; the macOS job runs these tests.
- Commit `feat(runner): launcher app that holds the privacy grants`

### Task 4b2.3: Cleanup after a run
- `runner/cleanup.rs`. A pure function gets the processes before and after and the runner's pid, and
  returns the processes to end: the runner user's processes whose (pid, start time) is new, except
  - the runner, its parents and its descendants, and descendants of root's `sshd` (by real path) or
    of the guest agent. The guest agent only counts if it was there before the run and has its
    known path. Not tried with a real SSH session;
  - Apple's own services: parent launchd, and a real path below one of a short list of service
    folders, or a widget (`.appex`) of an app in `/System/Applications`. Nothing in `/bin`,
    `/usr/bin` or a `usr/bin` inside a framework (Ruby's, for example), not the apps in
    `/System/Applications` themselves, not `jsc`. The list comes from snapshots.
- **Snapshots** recorded again on the VM with real paths (2026-11-29); the rows that matter are
  in the tests. Idle for 90 s: one service and one `tart exec` child, both kept. After a sandboxed
  run that opened apps and left processes running: 16 new, 9 of them to end (three apps, Terminal's
  shell, and a `sleep` with a faked name, `ruby`, `perl`, `osascript` and `jsc`, all with launchd as
  their parent). iOS test: none, the simulator was off again afterwards. A simulator booted with
  `simctl boot`: 113, one service left after the shutdown (3 s). `jsc` lies in a system folder, so
  it has to be named. `/usr/local` belongs to root there, `/usr/local/bin` to `admin`.
- **Notes on disk:** before each run, its processes and booted simulators go into
  `~/hyperhq/baselines/<run>` (closed for runs), because a run may kill the runner. If they cannot
  be noted, the run does not start. After a reboot (pid 1 has another start time) the notes are
  dropped.
- **Only while no run is active:** new runs wait for a running cleanup. With several runs, the
  cleanup waits until none is active, and the oldest note covers all of them. A new runner cleans
  up before its first poll.
- **Order at the end of a run:** private folder with its secrets deleted, uploads, cleanup, exit
  report (after it the server may send the next run).
- **Simulators:** ask CoreSimulator's own `simctl` (checked on the VM, never through `xcrun`) for
  booted devices as JSON, with a timeout, and shut down the new ones. If that fails, their
  processes are ended like the others.
- **In up to five rounds**, each with a new list, because a process can start another one when it
  is told to end: first SIGTERM and 2 s, then SIGKILL. After each list, and before any signal, the
  runner checks that its launcher is still its parent. Otherwise a new launcher and its runner
  would look like leftovers.
- **If it does not finish** (a tool was killed, or processes keep coming back), the notes stay, the
  runner takes no new work and tries again before each poll. The poll carries the reason as
  `blocked`, and queued runs show it. A hostile run can stop the runner this way, but not hide what
  it left behind.
- **Nothing ends, and no more simulators are shut down,** once the owner uses the VM. The marker is
  checked before each shutdown and in each round. What still runs is logged and the notes are dropped.
- **How the runner knows (owner, 2026-11-29: a marker, not input or Screen Sharing):**
  `/usr/local/hyperhq/in-use`, a regular file (not a link) **owned by root**. A file `admin` could
  write would not do: the processes this cleanup is for run as `admin` outside the sandbox and
  could create it. Its folder must belong to root too and be writable for nobody else; otherwise `admin` could put a
  file of root's there. `hyperhq mac open` (S6) sets the marker over SSH with `admin`'s password from the
  owner's keychain. Screen Sharing does not tell the client when it is closed, so the marker counts
  for 8 hours from its modification time: it protects a run if it was set less than 8 hours before
  the run started, or at any time up to the cleanup. `/usr/local` and `/usr/local/hyperhq` must
  belong to root as well (check on the VM).
- **Until S6** nobody sets the marker automatically. Someone who uses the VM by hand sets it there
  with `sudo touch /usr/local/hyperhq/in-use`. While passwordless sudo is on (until S6, or with
  "agents may sudo"), an escaped process can set it too.
- Known limits: with `max_runs` above 1 and no pause between runs, the cleanup never gets its turn.
  A process started with `launchctl submit` may keep coming back, which blocks the runner until
  someone steps in (not tried). An escaped process can change the notes, like everything else of
  `admin`'s. It can also add an SSH key for `admin`, log in over SSH and hide below `sshd`. An
  Apple program that runs scripts and is not on the exclusion list is kept. With SIP off, a run may
  be able to load code into a service program (not tried).
- **Apps that come back:** after a VM restart, an app a run had opened was running again (parent
  launchd, started at boot). Probably macOS reopening apps at login; not confirmed. Ending the app
  after the run may be enough. Check it on the VM; otherwise setup (S6) turns the reopening off.
- Tests: the VM's processes (what ends, what stays), each exception, a reused pid, a restarted
  launcher and runner, the marker (owner, link, age). The whole cleanup with a made-up list:
  stubborn processes, one that starts another when told to end, a killed tool, a missing launcher,
  a reboot, the marker, several notes and a damaged one. The real `hyperhq-procs` (read only), an
  active run, the block on new work, a stopping runner; with `cleanup` off nothing is noted.
  Breaking five of these rules on purpose made their tests fail.
- Commit `feat(runner): end what a run leaves behind`

### Task 4b2.4: macOS release
- `scripts/package-macos.sh <tag> <out>`: release build, `hyperhq-procs`, launcher, LaunchAgent plist →
  `hyperhq-<tag>-aarch64-apple-darwin.tar.gz` and `SHA256SUMS-macos`. `ops/update.sh` checks
  `SHA256SUMS` with `--strict`, so that file stays Linux-only. Run the script here to test it.
- `release-please.yml`: an `artifacts-macos` job on `macos-15` with the same condition as
  `artifacts`, so a manual run builds it as well. If it fails, the Linux package is not affected. A
  manual run for a tag without the script skips the macOS package with a notice.
- Check the deployment targets of both binaries. Before the push, tell the owner that the job runs
  on each release and on a manual run, and about how long it takes.
- Commit `ci(release): macOS package with runner and launcher`

### Task 4b2.5: On the VM – done (2026-11-29)
- The owner approved the install as root and added both grants twice, because the launcher changed
  once more. Results, also what was not tested: `docs/spikes/mac-runner-vm.md`.
- It led to two fixes: the launcher has a `__RESTRICT` section (with SIP off, the hardened runtime
  does not keep injected libraries out), and the worker takes runner uploads and events up to
  16 MiB. Axum's default of 2 MB had lost larger results since S2b/S3.

## S5: sudo (`feat/runner-sudo`) – outline

- Migration: the next free company number (034 is `runs.runner`), `…_runner_sudo.sql`: `sudo_requests (id, runner_id, run_id, command, reason, status, output, created_ms, decided_ms)` (approval rows reuse the inbox).
- MCP tool `request_sudo(command, reason)` (runner runs only) → approval → on approve the root helper fetches it (`POST runner/root/poll`, own token `ghq_rr_<slug>_…`), runs it as root in the run's workdir with a timeout, posts output; the tool call waits up to the approval timeout.
- Homebrew refuses `brew install` as root (`check-run-command-as-root` in `brew.sh`, checked in 7.0.17), and runs have it read-only. The helper therefore has to run an approved `brew` command as `admin`, outside the run's sandbox. Test: an approved `brew install` runs as `admin`, other commands as root.
- "agents may sudo": runner setting; the root helper writes/removes `/etc/sudoers.d/admin-nopasswd`; `max_runs` forced to 1 (higher only with a warning flag).
- Tests: approve → output returned; deny → refusal; sudo on → `max_runs` 1; root token cannot poll jobs and vice versa.

## S5b: Click command (`feat/runner-ui`) – outline, before S6

A `hyperhq` subcommand that agents on a runner use to read, click and type through the
Accessibility API (System Events fails in the sandbox). Write a short design first: commands,
output and how to address elements. Test typing on the VM. Then update `MAC_NOTE`.

## S6: Mac client (`feat/mac-client`) – outline

From S4b-2: setup writes `cleanup = true` into `runner.toml`, makes sure `/usr/local/hyperhq` belongs
to root, and `open` sets the marker `/usr/local/hyperhq/in-use` (as root, `touch`) before it opens
the screen. If it cannot set the marker, it says so and does not open the screen. It installs
`hyperhq-procs` next to the runner (root-owned) and limits the size of `runner.log` (`newsyslog`;
during an outage it grows by about a line per second). Also, from the VM:
- **Privacy entries:** after the launcher changes, the old entries still look switched on but do
  not count. Setup and `upgrade` check `--status` through `open` (never from a shell) and guide the
  owner through removing (−) and adding each entry again. Switching it off and on is not enough to
  rely on.
- **`stop` shuts the VM down from inside** (`sudo /sbin/shutdown -h now`). After a `tart stop`, the last
  writes were missing.
- **Xcode's "External Agent Access":** setup guides the owner to "Never" (Xcode runs outside the
  sandbox; "Always" is preselected). Check whether it can be set without the dialog.
- **SIP is off in the image.** The launcher copes with injected libraries there. Decide whether setup
  should require SIP.

From the spike:
- **Guest agent:** install a root-owned copy of `tart-guest-agent` outside Homebrew, point the root
  daemon at it, and check for other files that root runs but `admin` can change.
- **Privacy step:** one permission at a time. Open the pane by URL (its title differs between macOS
  versions), wait for the grant, then take a test screenshot so that the window-picker prompt comes
  during setup. Skip what is already granted.
- **Guest updates and disk growth:** macOS in the VM may prepare updates on its own; the image
  grew by about 19 GB during the spike. The owner decides how the VM handles updates.
- **Shell commands:** the client uses absolute paths and no login shell in the VM. The login PATH
  lists `~/Library/pnpm`, which runs can write, before the system folders.

- `crates/hyperhq/src/mac/` (`#[cfg(target_os = "macos")]` for the commands, pure helpers testable everywhere): `setup` steps 1–9 of the spec, printed before they run and idempotent; `open`, `start`, `stop`, `pause`, `status`, `reset`, `upgrade`, `remove`, `sudo on|off`, `password`.
- Pinned Tart and Softnet releases with sha256; LaunchAgent plist for `tart run --no-graphics --suspendable --net-softnet-allow …`; keychain via `security`.
- Tests: fake `tart`, `ssh`, `security`, `sudo` scripts on `PATH` that log their argv (like `fake_ssh`); assert the command sequence of `setup` on a fresh state and on a re-run (skips done steps), `reset` asks before deleting folders with unpushed work, `remove --all`.
- `hq-ios`: spikes 4, 6 (optional), 7, 8, 9, 10; then the end-to-end check with a real `run_on` agent.

## S7: Runners page and docs (`feat/runners-page`) – outline

- `web/src/views/company/Runners.tsx` next to `Hosts.tsx`: list with state, last poll, current runs, protocol and CLI, "not ready" reasons, "no Softnet" warning; add (label, max runs) → pairing code; pause; revoke; sudo switch; "Show password"; "Open screen" (`vnc://admin@<VM IP>`, "works in a browser on that Mac").
- Docs per the spec's "Docs" section; `TODO.md`: item 7 done, new items (own IPSW image, Linux/Windows runners, Shortcuts, egress filter).
- Tests: vitest for the page (add shows code once, revoke asks first).
