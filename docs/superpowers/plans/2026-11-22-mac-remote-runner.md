# macOS Remote Runner Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Agents with `run_on: <label>` run their `claude` CLI inside a macOS VM on the owner's Mac: a runner in the VM dials out to the front over HTTPS, takes jobs, runs each in a Seatbelt sandbox, and streams back; a `hyperhq mac` client sets the VM up and opens its screen.

**Architecture:** The server keeps scheduling, watchdog and outcome logic unchanged by running `supervise` over a `Process` seam: a local child, or a remote run whose stdout is fed by the events route and whose signals become control messages in the runner's poll answer. Paths a run sees are rendered for its `Place` (server or runner VM). The runner is a subcommand of the same binary (`hyperhq runner`), OS-neutral except for the sandbox; the Mac client is `hyperhq mac …` (macOS only).

**Tech Stack:** Rust (axum, rusqlite, tokio, reqwest 0.13 rustls – all present), macOS `sandbox-exec`, Tart, React 19 + vitest.

**Spec:** `docs/superpowers/specs/2026-11-20-mac-remote-runner-design.md`

## Global Constraints

- Runner token `ghq_rk_<slug>_<hex>`; only the hash is stored; valid only on `runner/*` routes. The front forwards it to the worker as `authorization: Runner <token>` (never `Bearer`, which the worker treats as a service key).
- Root token `ghq_rr_<slug>_<hex>` (from S5, a second one per runner): only its hash is stored, and it is valid only on `runner/root/*`. The runner token is not valid there.
- Run tokens reach the front as `authorization: Run <token>` and are valid only on `GET mcp/tools` and `POST mcp/call`, which the front forwards to the worker's MCP socket (`cfg.worker_mcp_socket(slug)`). `internal` and `health` stay blocked.
- Pairing code: one-time, 15 min; the VM password goes to the vault as worker-only `RUNNER_PASSWORD_<LABEL>`.
- `runner/poll` long-poll ≤ 30 s; server: no poll for 60 s while the runner has a run → `StopReason::HostLost`, requeue without attempt; runner: no successful poll for 120 s → SIGTERM to the group, 10 s, SIGKILL, keep task folders, upload first on reconnect.
- Event batches ≤ 1 s; every request body below the front's 16 MiB limit.
- Protocol version: server accepts its own and the previous one.
- `max_runs` default 1; with "agents may sudo" forced to 1 (no way around it; the stored value counts again when it is off).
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
| S5 | `feat/runner-sudo` | `request_sudo` MCP tool, approval, root helper (`hyperhq runner --root`, own token), "agents may sudo". | 1.5 d |
| S6 | `feat/mac-client` | `hyperhq mac setup|open|start|stop|pause|status|reset|upgrade|remove|password`, Softnet, privacy step. Tested against fake `tart`/`ssh`/`security` scripts. | 2.5 d |
| S7 | `feat/runners-page` | Runners page (add/pairing code, pause, revoke, sudo, show password, open screen), docs (`architecture.md`, `ops/README.md`, `manual.md`), TODO follow-ups. | 1 d |

Total ≈ 12 days plus the spike on `hq-ios`. Until S7, pairing on the real VM goes through the API (`POST runners`).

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
- Removing a runner deletes it (like hosts); there is no `revoked_ms`. The `sudo` setting comes with S5 (migration 035).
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

## S5: sudo (`feat/runner-sudo`) – detailed

An agent on a runner asks for one command as root (`brew` as `admin`). An admin says yes, a root
helper in the VM runs exactly that command, and the tool call returns its output.

### Decisions (owner, 2026-11-30)

1. **"Agents may sudo" lets `request_sudo` run without asking a person (5.6).** Every command still
   goes through the helper (log, time limit, stop), and the helper never touches `/etc`. Scripts
   that call `sudo` themselves do not work; the agent asks for the whole script instead. This
   replaces the agreed sudoers rule, for this reason: on the developer's Mac (macOS 27.0.1, SIP
   on), **Seatbelt does not start setuid programs, and `sudo` is one.** Tried with `top` and `ps`,
   not with `sudo`: both fail with "Operation not permitted" even under `(allow default)`. There
   the rule alone would only give root to what has left the sandbox. Not checked in the VM (27.2,
   SIP off).
2. **Only people who are company admins may say yes (5.2).** Root in the VM reaches every project's
   runs there and the runner token. Other approvals can still be decided by anyone who may work
   on the task.
3. **The call waits up to 4 minutes for a person (5.2).** Then the run ends (`WaitingHuman`), and a
   later yes wakes the agent, which makes the same call again. The woken run starts fresh: its
   context, its `tmp` and the apps it opened are gone.
4. **A command still running when its run is stopped or has ended is stopped (5.3, 5.5).** That can
   leave an install half done.

Not decided here, still open: whether private code may stay in the shared Cargo and npm caches.

### Rules for this slice

- **A yes covers one run of one command**, for this agent, task and runner, and counts for 24 hours.
  Unlike with `approve`, the same command needs a new yes afterwards. Nothing is ever run twice
  or retried automatically. If it is not known whether a command ran, the agent is told so.
- **A command starts only while its agent's run is running and that run has called
  `request_sudo`**, never by the yes alone.
- **The helper trusts only its own files and the server.** The server URL, the user and the token
  come from `/usr/local/hyperhq/root/` (root-owned, `0700`; files `0600`), never from
  `~admin/hyperhq/runner.toml`, which `admin` can write. The user's uid and home come from the
  user database, not from the runner's poll, which anyone with the runner token can fake. It listens on nothing.
- **The yes covers the text of the command, not the files it uses.** A run can change a script or
  a `.pkg` in its folder after the yes. The inbox says so.
- **Tests never run as root, use `sudo` or write to `/etc`.** `--unprivileged` runs the helper in
  tests as the current user and refuses to run as root. Without it, the helper refuses to run as
  anyone else. Tests stop only processes they started, and the cleanup stays off.
- No change to `mac/launcher`, no new crate, no `unsafe`.
- **Numbers:** a call takes up to 240 s (our `mcp-stdio --url` gives up after 300 s), a command
  600 s, then SIGTERM and SIGKILL 10 s later. The last 32 KiB of output are kept. The helper
  counts as online for 60 s after a poll, which waits up to 25 s (2 s while a command runs).
  According to Anthropic's docs, the CLI's own limits for stdio servers are longer, and `-p` does
  not move the call to the background. Not tried (5.8).

### Review focus for S5

1. A root token on the runner's routes, or a runner token on the root routes: 401. → 5.1
2. A request made to look like something else (line breaks, hidden characters, a tail that does
   not show), or an `approve` call that claims to be `request_sudo`: never runs as root. → 5.2
3. A yes used twice: two calls at once, a lost poll answer, a helper restart. At most one run of
   the command. → 5.2, 5.3
4. `repo` replaced by a link, before or after the check: refused, or the folder that was opened is
   used. → 5.4
5. A run that ends while its command waits or runs: a waiting one never starts, a running one is
   stopped, and the cleanup does not count as done before that. → 5.3, 5.5

### Task 5.1: Root token and records
**Files:** new `db/migrations/company/035_runner_sudo.sql` (add to `db/mod.rs`) and
`worker/sudo.rs`; `worker/runners.rs`, `worker/api.rs`, `front.rs`. 035 is claimed in the shared
notes. It is free on `main`, in the open PRs and on every branch and worktree here.

**Produces:**
- `runners` gets `root_token_hash TEXT` (unique index), `root_last_poll_ms INTEGER` and `sudo
  INTEGER NOT NULL DEFAULT 0`.
- `sudo_commands`: `id` (primary key, references `approvals(id)` with `ON DELETE CASCADE`),
  `runner`, `run_id` (the run that asked last), `command`, `reason`, `run_as` (`root`|`admin`),
  `state` (`asked`|`parked`|`ready`|`running`|`done`), `workdir`, `exit_code`, `signal`, `note`,
  `output`, `created_ms`, `finished_ms`, `delivered_ms`. The yes or no stays in the `approvals` row.
- `runners::pair(…) -> Option<Paired { name, token, root_token }>`. `POST runner/pair` also returns
  `root_token`, `ghq_rr_<slug>_<hex>`; only its hash is stored. `runners::by_root_token(c, token)`.
  A new pairing replaces both tokens. A runner paired before S5 has no root token and has to be
  paired again.
- `RootCaller { name }`, read from `authorization: Runner <token>`. The front passes `ghq_rr_` on
  like `ghq_rk_`, so only to `runner/*`. The worker tells them apart by the hash column.
- `sudo::close_open(c, runner, note)`: every unfinished command becomes `done` with that note.
  `pair` and `delete` call it (a new VM must not run the old one's commands).

- [ ] Tests first: `pair_gives_two_tokens_and_a_new_pairing_ends_both`;
  `the_root_token_opens_only_the_root_routes` (401 both ways, also through the front; 403/404 as
  today outside `runner/*`); `pairing_again_and_deleting_close_open_commands`.
- [ ] Run `cargo test --workspace sudo` and `… root_token`, see them fail, build it, see them pass.
- [ ] Commit `feat(runner): root token and records for sudo commands`

### Task 5.2: `request_sudo` and the decision
**Files:** `worker/sudo.rs`, `worker/mcp.rs`, `worker/api.rs`, `worker/notify.rs`,
`worker/scheduler.rs`, `telegram.rs`, `run/briefing.rs`, `web/src/views/Inbox.tsx`,
`web/src/logic.test.ts`.

**Consumes:** 5.1. **Produces:** `sudo::check(command, reason) -> Result<RunAs, String>`,
`sudo::request(st, caller, command, reason) -> ApiResult<Value>` and `Scheduler::sudo_wake:
Arc<tokio::sync::Notify>`.

- **Offered** in `tools/list` only when the run has a runner (`RunCaller` gets `runner:
  Option<String>`, from `runs.runner`). `dispatch` checks this too. Chats and mentioned agents do
  not get it. If the helper is not online, the call fails at once and asks nobody.
- **Text:** `command` is one line of printable ASCII, 1–1000 characters. Longer or other commands
  go into a script. `reason` is 1–300 characters without control, zero-width or
  direction-changing characters. `run_as` is `admin` if the first word is `brew` or
  `/opt/homebrew/bin/brew`, else `root`. The whole line runs as that user, so a mistake here never
  adds rights: `cd x && brew …` runs as root, and `brew` refuses.
- **Find or create:** an undelivered row for the same task, agent, runner and command is used
  again. If it is `asked`, `parked` or `ready`, its `run_id` becomes this run, and a `parked` one
  without a decision is `asked` again. A `running` one keeps its `run_id`: otherwise a new run
  would undo the cancel of the old run's command. A result from an earlier run says when the
  command ran. An unused yes and a result nobody fetched are closed after 24 hours. Otherwise, in one transaction: an `approvals` row (`tool_name` `request_sudo`, `input`
  `{command, reason, run_as, runner}`, `key` = its own id, so the unique index never joins two),
  the `sudo_commands` row (`asked`), an inbox item of kind `sudo` and the audit entry `sudo.request`.
  **Only a `sudo_commands` row makes it a sudo request,** never the tool name: an agent can give
  `approve` any name.
- **The wait** runs in a task of its own, so a dropped connection cannot leave it half done. It
  looks again on `sudo_wake`, at least once a second. Each step is one transaction that checks the
  old state:
  - denied → "A person denied this." and the reason.
  - allowed, and the run still running → `ready`, with the run's `workdir` from its job.
  - `done` → exit code, signal, note and output, until `mcp-stdio` confirms that the CLI has them
    (changed after the review, see below). Two calls at the same time get the same result.
  - the run has ended → a pending row becomes `parked` and the task `blocked`, unless the task is
    already done or cancelled.
  - after 240 s: still pending → the same, and the run ends with `WaitingHuman`. If the
    decision came first, the wait handles that instead. `ready` → `parked` and an error (the helper
    did not take it; the yes stays valid). `running` → "still running, make the same call again for
    the output"; the run goes on.
- **When the worker stops,** a waiting call does not hold it up: `worker/mod.rs` drains the runs as
  usual and then aborts the MCP server. The row stays `asked`. The requeued run makes the same
  call and goes on with it.
- **Deciding** stays `POST approvals/{id}/decide`. With a `sudo_commands` row, it needs a person
  (`ActorKind::Human`) with `ManageCompany`, as well as today's checks. It wakes `sudo_wake`. It
  starts a new run only when nobody waits (not `asked`, or the asking run is no longer running).
  Otherwise the answer would start a second run. It closes the task's `sudo` inbox item once none
  is pending, separately from `approval`.
- **Inbox and messages:** kind `sudo`, so that `notify` asks the company's admins, not the
  department lead or the task's creator. Text: `{agent} wants to run as {run_as} on {runner}:
  {command}`, then the reason on its own line. Telegram buttons (`BUTTONS` and `DECISIONS` get
  `sudo`, same route) only if the command is at most 300 characters and so shows in full. Add
  `sudo` next to `approval` in the scheduler's check for a run that asked a person, in the check for
  a review without a verdict, and in the rule for which inbox items cannot be dismissed
  (`api.rs`, `"question" | "approval" | …`).
- **Other readers of `approvals`** leave out rows that have a `sudo_commands` row: the query in
  `notify::escalate` (otherwise a reminder about a Bash request could carry buttons that allow a
  root command) and the one in `decide_approval` that decides whether to close the `approval` item.
  Kind `sudo` is not escalated: the admins were asked at once.
- **Web:** `list_approvals` adds `sudo: {runner, run_as, reason}` from the joined row, or null.
  `toEntries` uses it, never `tool_name`: title `{agent} wants to run a command as root on mac`,
  the reason, the command in full, and the note "Files this command uses can change until it
  runs." The plain `sudo` inbox item is left out of the list, as `approval` is.
- **Briefing:** the approval note's "call it again with exactly the same input" also fits here; say
  that `request_sudo` then runs the command and returns its output. `MAC_NOTE` points to
  `request_sudo` for root and `brew install`, says that `sudo` itself does not start, that files
  for the command belong in the task folder, and that the same call fetches a missing output.

- [ ] Tests first, in `mcp.rs` and `sudo.rs` (the test plays the helper through the database and
  sets a short wait through a `WorkerState` field, default 240 s):
  - `request_sudo_is_offered_only_on_a_runner` (not on the server, in a chat or when mentioned)
  - `request_sudo_needs_an_online_helper` (no approval is created)
  - `sudo_text_is_one_visible_line` (newline, tab, ESC, U+202E, U+200B, `é`, empty, 1001 chars)
  - `brew_runs_as_admin_and_the_rest_as_root` (`brew install jq`, `/opt/homebrew/bin/brew x` →
    admin; `brewx`, `cd x && brew y`, `sudo brew x` → root)
  - `an_allowed_command_returns_its_output`, `a_denied_one_returns_the_refusal`
  - `one_yes_is_one_run_of_the_command` (two calls at once: one result; a third call needs a new yes)
  - `a_yes_is_bound_to_agent_task_runner_and_command_and_ends_after_a_day`
  - `without_an_answer_the_run_ends_and_a_later_yes_wakes_it` (`waiting_human`, one queued run, its
    call runs the command) and `a_yes_during_the_call_starts_no_second_run`
  - `only_an_admin_decides_a_sudo_request` (member with `WriteTasks` 403, service key 403, admin ok)
  - `a_new_run_gets_the_old_runs_result_but_does_not_keep_its_command_alive` (also: a result older
    than a day is not returned)
  - `an_approve_call_named_request_sudo_never_runs_as_root`
  - `a_reminder_for_an_approval_never_carries_a_sudo_request` and
    `a_pending_sudo_request_does_not_keep_the_approval_item_open`
  - `sudo_requests_notify_the_admins` (not the lead; a `ref_id` only up to 300 characters)
- [ ] Vitest: `a sudo request shows who runs what, where and why`; a plain approval named
  `request_sudo` without `sudo` looks like any other.
- [ ] See them fail, build it, see them pass: `cargo test --workspace sudo`, `pnpm test`. Look at
  the inbox entry in the browser, with a 1000-character command and a long reason.
- [ ] Commit `feat(runner): agents can ask for a command as root`

### Task 5.3: Routes for the helper
**Files:** `worker/api.rs`, `worker/sudo.rs`. **Produces** (both need `RootCaller`):
- `POST runner/root/poll` `{"running": id|null, "wait_ms": n}` → `{"command": null | {"id",
  "run_as", "command", "workdir"}, "cancel": bool}`, and sets `root_last_poll_ms`. A command goes out only
  when none is `running` on this runner, the row is `ready` and its run is still running with this
  runner. The same statement makes it `running`, so it is handed out at most once.
- If the poll does not list the command that is `running` here, the command becomes `done` with the note
  "The helper lost track of this command. It may have run, fully or in part." It is never sent again.
- **`cancel`** is true once a stop was sent to the command's run (`Live.signalled`, read through a
  new `Board::ending(run) -> bool`, which is also true when the run is not live), when the run is
  no longer `running`, or when the command is not this runner's running one (paired again). Not
  only after the exit report: that comes after all uploads and the cleanup. If the CLI exits by
  itself, the command is stopped only after the exit report. `ready` commands use the same check.
- `POST runner/root/commands/{id}/result` `{"exit_code", "signal", "note", "output"}` → 204, or 404
  unless it is `running` on this runner. Adds the audit entry `sudo.done` (exit code, signal, note;
  never the output) and wakes `sudo_wake`. The worker cuts `output` and `note` as well (32 KiB
  and 500 characters): the helper's limits are not trusted.

- [ ] Tests first: `a_command_is_handed_out_once` (two polls at once),
  `a_command_whose_run_ended_is_not_handed_out`, `a_lost_command_is_done_and_says_so`,
  `a_running_command_is_cancelled_when_its_run_is_stopped` (before the exit report) and
  `…_when_its_run_ends`,
  `results_come_only_from_the_runner_that_runs_it` (another runner, a late or second result: 404),
  `long_output_is_cut_to_its_end`.
- [ ] See them fail, build it, see them pass. Commit `feat(runner): routes for the root helper`

### Task 5.4: The root helper
**Files:** new `runner/root.rs`, new `mac/root-helper/dev.hyperhq.root-helper.plist`, `main.rs`,
`runner/mod.rs`, `scripts/package-macos.sh`, `tests/runner.rs`, `tests/launcher.rs`.

**Produces:** `hyperhq runner --root`, and `--root --unprivileged --home <dir>` for tests.
`--root` cannot be combined with `--no-sandbox` or `--launcher-pid`. Code:
`runner::root::run(unprivileged: Option<&Path>, shutdown) -> anyhow::Result<()>`.

- **Files:** `/usr/local/hyperhq/root/{root.toml,token}` (with `--unprivileged`
  `<home>/hyperhq-root/`). `root.toml`: `server`, `user`, `allow_http` (default false), unknown
  keys refused. The folder and both files must belong to the helper's user, be no links and be
  closed to group and others; each file is checked on the opened file. Without `allow_http`, only
  `https://` is taken (otherwise anyone on the way could send commands as root). No redirects.
  `user` must exist and must not be root.
- **Working directory:** `fn open_workdir(home: &Path, workdir: &Path) -> anyhow::Result<OwnedFd>`.
  It must be below `<home>/hyperhq/tasks/`, with plain names only. At its start, the helper resolves
  the home from the user database once (`canonicalize`; the parent of a real home belongs to root,
  and the tests' homes lie below `/tmp`, which is a link on macOS). It opens every folder of
  that path and below it with `openat` and `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`. The helper calls `fchdir` on the
  result, starts the command (which inherits the folder) and goes back to `/`. A path passed to
  `current_dir` would be looked up again, and a run could swap it in between. The helper runs one
  command at a time, so changing its own folder is safe; that is why tests run it as its own process.
- **Command:** `/bin/sh -c <command>`, environment cleared, stdin `/dev/null`, its own process group,
  stdout and stderr in one pipe.
  - root: `HOME=/var/root`, `USER` and `LOGNAME` `root`, `PATH=/usr/bin:/bin:/usr/sbin:/sbin`. No
    Homebrew and no `/usr/local/bin` (both `admin`'s), no `TMPDIR`.
  - admin: uid of `user`, gid of the group `admin` (casks write to `/Applications`;
    according to std's docs, `uid` drops all other groups, and `groups` is not stable; checked in 5.8), `HOME`, `USER` and `LOGNAME` of `user`, the same `PATH` plus
    `/opt/homebrew/bin` at the end. No `sudo` or `su` in between: signals reach the command
    directly, and no login file is read. It is outside the sandbox. `fn spec(run_as, user) -> Spec
    { ids: Option<(u32, u32)>, env }` is pure, so both cases can be tested without root.
- **Ending:** on the time limit, on `cancel` and when the helper stops: SIGTERM to the group, 10 s,
  SIGKILL. After every command, SIGKILL to what is left of its group. Then the output is read for
  at most 2 s more, because a process that left the group can keep the pipe open. The note says
  what happened ("stopped after 600 s", "stopped: its run ended", "ended by signal 9", "could not
  start: …"). Polls go on while a command runs, so `cancel` arrives within about 2 s.
- **Result:** sent until the server takes it or answers 4xx; until then, polls still list the
  command and no new one starts. When the helper stops, it ends the command and tries to send the
  result for up to 5 s. After that, the next helper's first poll reports it as lost.
- **LaunchDaemon:** `dev.hyperhq.root-helper`, `RunAtLoad`, `KeepAlive`, `ExitTimeOut` 30, log in
  `/var/log/hyperhq-root-helper.log`. No `Umask`: approved commands would inherit it. The log gets
  ids, exit codes and notes, not commands or output. The package script includes the plist. S6
  installs it; until then, that is done by hand.
- **Known limits (in the code and the spec):**
  - A process that leaves the command's group (a daemon, for example) is not stopped. If it runs as
    root, it stays; a person approved its start. If it runs as `admin`, the cleanup ends it.
  - If the helper is killed (only root can do that) or crashes, its command may go on. The agent is told that it
    may have run.
  - A run can kill commands that run as `admin` (SIGKILL leaves the sandbox). The result then says
    "ended by signal 9". A run cannot signal root's commands or the helper.
  - A command that runs as root can set the owner's marker, change the runner or get its token.
    That is part of saying yes to it.

- [ ] Unit tests first: `the_workdir_is_opened_without_following_links` (a link as `repo`, the task
  folder or `tasks`; `..`; outside `tasks/`; another home; a plain folder is accepted),
  `a_folder_swapped_after_opening_is_not_used` (rename the opened folder and put a link in its
  place; the open folder still has the old inode), `admin_and_root_get_their_own_ids_and_environment`,
  `files_others_can_read_or_replace_are_refused` (mode, link, folder mode),
  `only_https_unless_allowed`, `helper_refuses_the_wrong_user` (pure: `(uid, unprivileged)`).
- [ ] E2E in `tests/runner.rs`, with the real front, worker and runner and the helper as its own
  process with `--unprivileged`:
  - `an_approved_command_runs_in_the_task_folder_and_its_output_returns`: `pwd; echo out; echo err
    >&2; exit 3`, returned with its folder, both outputs and exit code 3. `env` shows nothing of the
    helper's environment (a canary variable set on the helper is missing).
  - `stopping_the_run_ends_its_command`: the command writes its pid and starts a `sleep` in its
    group; after Stop, both are gone within 15 s. The test looks at and ends only these pids.
  - `a_restarted_helper_does_not_run_a_command_again`: the command adds a line to a file and
    sleeps; after the helper is killed and started again, there is one line and the agent is told
    that it may have run. The test ends the leftover sleep it started itself.
  - The time limit is a unit test of `execute(…, limit)` with a `sleep` and a short limit, not a
    flag. `fake-claude` gets a new scenario that calls `request_sudo` with the task description as
    the command (code in `crates/fake-claude/src`; recorded fixtures stay as they are).
- [ ] `plutil -lint` checks the new plist. The other tests run on Linux and macOS. The macOS job gets
  a little longer (estimate under 10 s, plus building); tell the owner the measured time before
  the push.
- [ ] See them fail, build it, see them pass. Commit `feat(runner): root helper for approved commands`

### Task 5.5: The cleanup waits for approved commands
**Files:** `runner/cleanup.rs`. **Produces:** `fn helper_command(now: &[Proc], exe: &str) ->
Option<&Proc>`: a process of any user below a process with uid 0 whose real path is the runner's own
program.
- `clean()` checks this for every list, **before** "nothing is left", the owner's marker and any
  signal. If it finds one, it fails with "an approved command is still running": the notes stay,
  the runner takes no new work and tries again before each poll. The exit report still goes out,
  which is what makes the server cancel the command, so the two do not wait for each other.
- So the cleanup never kills an approved `brew` halfway; only the helper stops it. What `brew`
  leaves running as `admin` outside the helper (`brew services start`, for example) is ended like
  everything else the run left. What root leaves running stays (as today). Files stay in both cases.
- A run cannot fake such a helper: it would need a process with uid 0. Programs of the same name
  that belong to `admin` do not count.

- [ ] Tests first (made-up lists, no signals): `an_approved_command_blocks_the_cleanup` (root's and
  `admin`'s, a grandchild too, and also with the owner's marker set),
  `only_roots_helper_counts` (the same path with uid 501, another path with uid 0, the helper
  without children), `what_brew_leaves_behind_is_ended` (parent launchd).
- [ ] See them fail, build it, see them pass. Commit `fix(runner): clean up only after approved commands ended`

### Task 5.6: "Agents may sudo"
**Files:** `worker/runners.rs`, `worker/remote.rs`, `worker/api.rs`, `worker/sudo.rs`.
- `sudo: bool` (default false) in `runners::Settings`, `Runner` and `RunnerPatch`, with
  the audit entry `runner.set`. Only admins can change it, as with all runner settings.
  `Runner::room() -> u32` is 1 while it is on, else `max_runs`, and `Board::claim` uses it. The
  stored `max_runs` stays and counts again after switching off. The outline's "higher only with a
  warning" is dropped: nothing needs it, and it would be a way around the limit. API only until S6/S7.
- **While it is on,** the `approvals` row starts as `allowed` with `decided_by` NULL (so it is not in anyone's
  timeline), without an inbox item. The audit entry `sudo.request` says `"auto": true`. This only
  happens with at most one run on the runner (`Board::in_use`); if others were already running when
  the setting was switched on, a person is asked. Everything else is as in 5.2–5.5. Switching it
  off affects new requests; a command already allowed may still run (within 24 hours).

- [ ] Tests first: `agents_may_sudo_leaves_room_for_one_run` (3 → 1 → 3) and
  `only_admins_change_agents_may_sudo`, `with_agents_may_sudo_nobody_is_asked` (output
  returned, audit has `auto`, no inbox item) and `with_a_second_run_active_a_person_is_asked`.
- [ ] See them fail, build it, see them pass. Commit `feat(runner): agents may sudo`

### Task 5.7: Review and docs
- [ ] Independent review of the whole branch against "Rules for this slice" and "Review focus for
  S5". Fix the findings, each with a test.
- [ ] `docs/architecture.md`: the root helper and what an approval covers. `TODO.md` item 7: S5 done.
  Then `cargo test --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace
  --all-targets -- -D warnings`, and in `web/` `pnpm test`, `pnpm typecheck` and `pnpm build`.
- [ ] Commit `docs(runner): root helper and sudo approvals`. Ask before the push (with the macOS
  job's time), then open the PR.

**Changed after the review:** the helper asks the server once more before each start. The runner
looks for an approved command again after its exit report, also without notes. An unanswered request
ends its run even when the call's connection is gone. Removing a runner says that a started command
may have run. Sudo requests show in an admin's inbox whatever their department.

**Decided by the owner (2026-12-01):** `delivered_ms` is set only when `mcp-stdio` has written the
result to the CLI and confirmed it (`POST mcp/ack`). Before, a lost answer and the same call again
made a new request, which "agents may sudo" ran without a person. The PR is opened before 5.8,
which has to be done before the merge.

**Known limits:**
- "Confirmed" means written to the CLI, not used by it. If the CLI ends before it uses the result,
  or cancels or drops the call but goes on, the same call is a new request. "Agents may sudo" then
  runs it without a person. What the CLI does on a cancel was not tested.
- A job that was already fetched can start its CLI beside an approved command, until the helper's
  next poll stops it (plus up to 10 s). It needs `max_runs` above 1, where runs and commands
  overlap anyway, so it stays. Nothing runs twice or without a yes.
- A person's no is bound to the exact command text: a changed command asks, and notifies, again.
- If the agent makes the same call again in the 300 ms before its unanswered run is stopped, a yes
  in that time can still start the command in that run, which is then not started or stopped partway.

**Closed after the slice (2026-12-02):**
- A root poll carries the helper process (`helper`) and its number (`seq`); a late or superseded
  one changes nothing. Kept in the worker's memory; a helper that sends neither counts as before.
- A person's no answers the same call for a day, until a person comments on the task.
- No new run goes to a runner whose helper still runs the command of a run that is over.
- One cleanup at a time: a second look waits instead of being skipped.

**Changed after the second review (2026-12-01, `44d9bb3..9a96821`, nothing critical or important):** a
yes after a request was parked no longer makes its command ready for another call of the ending run.
Two tests that hung when their rule was broken now fail.

### Task 5.8: On the VM (only with the owner's OK, before the merge)
Ask for the VM first, then separately for the install as root, for the test package that `brew`
installs, and for a run with the real `claude` CLI (it uses the owner's subscription). Stop below
10 GB free on the Mac. Test server as in 4b2.5, with `allow_http = true`. Keep the old runner binary
aside, do not change the launcher or the privacy database, delete nothing, and shut down from
inside. Note the hash, mode and owner of `/etc/sudoers.d/admin-nopasswd` before and after: they
must be the same.
- [x] **First, read only:** `top` under `(allow default)` (does Seatbelt refuse setuid programs
  here too?).
- [x] `id -u; pwd` gives 0 and the task folder. A denied command is refused. `admin` can neither read
  the token nor signal the helper.
- [x] `brew install` of a small formula runs as uid 501 and works without the other groups; `brew`
  after `cd … &&` runs as root and refuses. Not planned: a cask.
- [x] `repo` replaced by a link after the yes but before the command starts: refused. (Done with the
  task folder instead of `repo`.)
- [x] Stop during a root command, then during one that runs as `admin` (a long `brew` command): both
  end. The runner says it is blocked until then, cleans up and takes the next run. `kill -9` from a
  run ends the `admin` command (the result says so), but not root's.
- [x] `launchctl bootout` of the helper during a command, then start it again: the command is
  gone, nothing runs twice, and the agent is told.
- [x] No answer for 4 minutes: the run waits, and a later yes wakes it and runs the command. Once
  with the real CLI: a call that waits about 4 minutes returns its result and does not move to
  the background.
- [x] Write the results, also what was not tested, into `docs/spikes/mac-runner-vm.md`, with what is
  left in the VM. Commit `docs(runner): sudo approvals on the VM`

**Done (2026-12-01),** with a stand-in for the CLI and one run with the real one (allowed after
230.5 s). The long `admin` commands only started with `brew --version`, and the groups of a process
as `admin` were not checked. The helper in the VM is switched off but still installed. Results, also
what was not tested: `docs/spikes/mac-runner-vm.md`.

**Estimate:** about 1.5 days, not 1 (5.1–5.3 half a day, 5.4–5.5 half a day, 5.6–5.8 half a day),
without waiting times.

## S5b: Click command (`feat/runner-ui`) – outline, before S6

A `hyperhq` subcommand that agents on a runner use to read, click and type through the
Accessibility API (System Events fails in the sandbox). Write a short design first: commands,
output and how to address elements. Test typing on the VM. Then update `MAC_NOTE`.

**Done (2026-12-02):** `2026-12-02-mac-runner-ui-design.md`; results in
`docs/spikes/mac-runner-vm.md`. Not covered: the apps inside the iOS Simulator (accepted by the owner).

## S6: Mac client (`feat/mac-client`) – detailed

### Carried over from earlier slices

From S5b: setup and `upgrade` install `hyperhq-ui` next to the runner (root-owned); without it
`hyperhq ui` fails.

From S5: setup installs `dev.hyperhq.root-helper.plist` in `/Library/LaunchDaemons` and
`/usr/local/hyperhq/root/{root.toml,token}` (root-owned, folder `0700`, files `0600`, without
`allow_http`). The token is `root_token` from the pairing answer. `status` shows whether the helper
is online.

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

### Decisions (owner, 2026-12-02)

- **D1 SIP:** not required. `setup` and `status` say when it is off. TODO: try the runner with SIP on.
- **D2 Guest updates:** `setup` switches the VM's automatic checks, downloads and installs off. A
  new macOS comes with `upgrade --image` (a new VM).
- **D3 `sudo on|off`:** not part of the client (it has no admin credential). The switch is on the
  runners page (S7).
- **D4 Tart:** the client's own pinned copy in `~/Applications`, whatever else is installed. VMs and
  images in `~/.tart` are shared with it.

### Rules for this slice

- **Tests never reach a real tool.** `tests/mac.rs` runs the built binary with `PATH` set to a folder of
  fake scripts only and `HOME` set to a temp folder. So the client calls host tools by bare name
  (`ssh`, `security`, `sudo`, `curl`, `tar`, `launchctl`, `open`, `defaults`, `df`, `sw_vers`,
  `sysctl`, `ssh-keygen`, `visudo`) and Tart as `~/.local/bin/tart`.
- **In the VM, absolute system paths only**, no login shell, no Homebrew program run as root.
- **No secret on a command line on the Mac.** Passwords and tokens go through stdin.
- The default VM name is `hyperhq`, never `hq-ios`. Client state: `~/.config/hyperhq/mac/<vm>/`
  (`mac.toml`, `id_ed25519`, `known_hosts`).
- No new crates.

### Review focus

1. Setup interrupted at any step and run again: it continues, and never loses the VM's password
   (keychain first, then the VM).
2. `reset`/`remove` with unpushed work, or with a VM that cannot be asked: nothing is deleted without
   a typed `yes`; end of input counts as no.
3. A VM file a run could have planted (repository hooks, filters, `fsmonitor`, shell startup files,
   links) is not executed by `reset` or by something that runs as root.
4. A download that is not the pinned bytes is refused and nothing is installed.
5. `open` without the marker does not open the screen.

### Task 6.1: Host side and pure helpers
**Files:** new `mac/mod.rs` (clap `Cmd`, `run`), `mac/host.rs` (running tools, prompts, `mac.toml`),
`mac/render.rs`; `main.rs`, `lib.rs`.
**Produces:** `pub enum Cmd`, `pub async fn run(cmd: Cmd, vm: &str) -> anyhow::Result<()>` (refuses outside
macOS); `render::quote(&str) -> String`; `render::launch_agent(vm, tart, softnet: Option<&[String]>,
window: bool) -> String`; `render::sudoers(user) -> anyhow::Result<String>`;
`render::runner_toml(server) / root_toml(server, user, allow_http)`;
`render::image(choice, host_major) -> anyhow::Result<&str>`; `render::size(ncpu, bytes) -> (u32, u32)`;
`render::slug_server(url, allow_http)`.
Pins: Tart 2.42.0 and Softnet 0.26.0 (`github.com/openai/…`, sha256 as constants);
`macos-golden-gate-xcode:27.2`, `macos-tahoe-xcode:26.5`, `…-base` by digest.
Softnet sudo rule: `<user> ALL=(root) NOPASSWD: /usr/local/libexec/hyperhq/softnet` plus
`Defaults!…/softnet env_keep += "SENTRY_DSN CIRRUS_SENTRY_TAGS"` (Softnet re-runs itself through
`sudo -n --preserve-env=…`; no `SETENV`). A user name outside `[A-Za-z0-9._-]` is refused.
- [ ] Unit tests (all platforms): quoting survives `'`; the plist has `--no-graphics --suspendable
  --no-clipboard`,
  `--net-softnet-allow <ip>/32,100.100.100.100/32` and Softnet's folder first in `PATH`, and neither
  with Softnet declined; the sudoers text; sizes (half, at least 4 CPUs / 8 GB); image by host major;
  `http://` only with `--allow-http`.

### Task 6.2: setup, host steps (spec 1–7a)
**Files:** `mac/setup.rs`, new `tests/mac.rs`.
`hyperhq mac setup --server <url> [--image xcode|base] [--cpu n] [--memory gb] [--allow-http]`.
Steps, each with a probe and printed before it runs: check (arm64, macOS ≥ 26, free disk ≥ 20 GB, plus
the image size if it is not cached) → Tart (own copy) → Softnet (asks until it gets y or n; remembers a no;
installs only below folders that only root can change) → DHCP lease →
`tart pull` → `tart clone` and `tart set --cpu --memory --disk-size 140 --display 1280x800
--display-refit` (a VM that exists is kept and not resized) → LaunchAgent
`dev.hyperhq.vm.<vm>` (`RunAtLoad`, no `KeepAlive`) → `tart ip <vm> --wait 120`.
- [ ] Tests: `setup_on_a_fresh_state_runs_the_steps_in_order`, `a_second_setup_skips_what_is_done`,
  `too_little_disk_stops_before_the_pull`, `a_download_that_is_not_the_pinned_one_is_refused`,
  `no_password_or_token_is_ever_an_argument`.

### Task 6.3: setup, guest steps (spec 7b) and carry-overs
**Files:** `mac/guest.rs` (steps as `check`/`apply` shell scripts, marked `# hq:check <step>` /
`# hq:apply <step>` for the fake `ssh`).
`ssh -F /dev/null -i <key> -o ForwardAgent=no … admin@<ip>`; root as `sudo -k -S -p ''` with the
password on stdin (`sudo -n` while the image's rule is still there).
Order: `key` (through `tart exec`, so the image's default password is never used) → `password`
(keychain first, then account, auto-login, login keychain, then remove
`/etc/sudoers.d/admin-nopasswd`) → `sshd` (no password logins, `ZDOTDIR=/var/empty`) → `guest-agent` (root-owned copy in
`/usr/local/hyperhq/guest/`, daemon points at it; report other files root runs that `admin` can
change) → `xcode` (xcode image: licence, first launch) → `xcode-sandboxes` (SwiftPM sandbox defaults)
→ `locale` (time zone, keyboard layout of the Mac; a root marker records what was applied) → `updates` (off) → SIP (reported only) → `stop-services` (before new files, also on a fresh VM) → `files` (binary, `hyperhq-procs`,
`hyperhq-ui`, launcher when its version differs, both plists, `/usr/local/hyperhq` root-owned; from
the folder of the running binary, streamed into a root `tar`, no staging folder `admin` can write).
`runner.log`: **instead of `newsyslog`** (it cannot make launchd reopen the file) the runner truncates
it above 10 MB.
- [ ] Tests: order of the markers, re-run skips, the keychain is written before the password step.

### Task 6.4: pairing, CLI, privacy (spec 8, 9)
**Files:** `mac/pair.rs`, `mac/privacy.rs`; `worker/api.rs`, `worker/runners.rs`.
Server: `POST runner/pair` takes `"fresh_vm": bool` (unbind this runner's tasks, one inbox item per unfinished task) and
answers also `cli_version`; new `POST runner/cli` → `{"version"}` (runner token, read only).
Client: pairing code from stdin, `runner.toml` (`cleanup = true`), `token`, `root/{root.toml,token}`,
enable LaunchAgent and root helper. CLI: `@anthropic-ai/claude-code-darwin-arm64` tarball from the npm
registry, checked against the registry's `dist.integrity`, unpacked by root to
`/usr/local/hyperhq/cli/<v>/bin/claude` (no `npm` as root).
Privacy: for screen, then accessibility: `launcher --status` through `open`; if missing, open the pane
and Finder in the VM, show the screen, poll; then a test screenshot for the window-picker prompt.
Print the Xcode "External Agent Access: Never" step.
- [ ] Tests: server (`a_fresh_vm_pairing_unbinds_its_tasks`, `runner_cli_needs_a_runner_token`);
  client against a fake front: tokens reach the VM only on stdin; a skipped privacy grant is reported.
- Not built (spec step 9): the runner's self-test that reports "ready". New TODO item.

### Task 6.5: open, start, stop, pause, status, password, sudo
**Files:** `mac/control.rs`.
`open [--window]` (marker first; without it, no screen), `start [--window]`, `stop` (shutdown inside,
wait for `stopped`, disable the LaunchAgent), `pause` (`tart suspend`), `status` (VM, IP, Softnet,
runner, root helper, current runs, SIP, free disk, last log lines), `password`.
- [ ] Tests: `open_without_the_marker_opens_nothing`, `stop_shuts_down_from_inside`, status shows a
  stopped helper and a declined Softnet.

### Task 6.6: reset, upgrade, remove
**Files:** `mac/control.rs`.
`reset`: pull the image (hours; the old runner keeps working) → list repositories with uncommitted or
unpushed work, files outside a repository in task and chat folders, and repositories with submodules
(not looked into) (git with
`core.fsmonitor` and `core.hooksPath` off, under a Seatbelt profile without exec, writes or network;
detached commits and stashes count) → type `yes` (a VM this client did not create: its name) → delete
the VM → setup again, pairing with
`fresh_vm`. `upgrade [--image <tag>]`: new runner files only without an active run (services stopped and
waited for); files, CLI, restart, privacy check; `--image` is a reset. `remove [--all]`: same question; VM, LaunchAgent, keychain item, client
state; `--all` also the pulled image, Tart (only the client's own copy), Softnet and its sudo rule (found by their files, so after a plain
`remove` too; the image is then no longer known, and `remove` says how to delete it).
- [ ] Tests: `reset_asks_before_deleting_unpushed_work` (no and end of input delete nothing),
  `reset_asks_when_the_vm_cannot_be_reached`, `remove_all_removes_everything_it_installed`.

### Task 6.7: CI, docs, review
CI `macos` filter and job: `mac/`, `--lib mac::`, `--test mac`. `docs/architecture.md`, `TODO.md`
item 7, `ops/README.md` stays with S7. Review, then the list below.

### Task 6.8: On the VM (only with the owner's OK, step by step)
Only the VM can prove: which user `tart exec` runs as and that the key step works; password, auto-login
and keychain after a reboot (spike 9); the guest agent from its new place; `launchctl asuser`/`open`
for `--status` and the privacy flow; the pane URLs; Softnet with the sudo rule and with the Mac's
Tailscale (spike 8); `tart ip` with Softnet; suspend and sleep with a run going (spike 4); Screen
Sharing into the headless VM (spike 10); two VMs (spike 7); disk growth of `base` (spike 6,
optional); shutdown from inside and the marker; log truncation under launchd; whether "External Agent
Access" can be set without the dialog; `dscl` password change and the SecureToken; who owns
Xcode.app (root must not run what `admin` can change); `SetEnv ZDOTDIR` under the image's sshd; the
sandboxed git of `reset` on real task folders; what a real task or chat folder holds besides `repo`
and `results` (`reset` lists all else); that the folders `sudo install -d` makes for Softnet pass the
root-only check; the layout of the Tart and Softnet downloads (never
downloaded here); whether `--no-clipboard` stops sharing with the guest agent, works with
`--suspendable`, and what Screen Sharing's clipboard does; the updates and SIP settings; the CLI from the npm package under
Seatbelt; **the root helper of PR #139** (`helper` and `seq` in its poll, a stop while blocked, never
run on the VM); then end to end with a real `run_on` agent.

**Known limits:** a runner whose token was revoked does not pair again through `setup` (it sees a
token and this server): `reset`, or delete `~admin/hyperhq/token` in the VM first.

## S7: Runners page and docs (`feat/runners-page`) – outline

- `web/src/views/company/Runners.tsx` next to `Hosts.tsx`: list with state, last poll, current runs, protocol and CLI, "not ready" reasons, "no Softnet" warning; add (label, max runs) → pairing code; pause; revoke; sudo switch; "Show password"; "Open screen" (`vnc://admin@<VM IP>`, "works in a browser on that Mac").
- Docs per the spec's "Docs" section; `TODO.md`: item 7 done, new items (own IPSW image, Linux/Windows runners, Shortcuts, egress filter).
- Tests: vitest for the page (add shows code once, revoke asks first).
