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

## S2a: Runner records (`feat/runner-records`) – outline, detailed when S1 is merged

- Migration `033_runners.sql`: `runners (id TEXT PRIMARY KEY, label TEXT NOT NULL, max_runs INTEGER NOT NULL DEFAULT 1, paused INTEGER NOT NULL DEFAULT 0, may_sudo INTEGER NOT NULL DEFAULT 0, token_hash TEXT UNIQUE, pair_code_hash TEXT UNIQUE, pair_expires_ms INTEGER, state TEXT /*json: version, os, cli versions, sandbox check, vm ip, home, free disk, runs*/, last_poll_ms INTEGER, created_ms INTEGER NOT NULL, revoked_ms INTEGER)`; `task_runners (task_id TEXT PRIMARY KEY, runner_id TEXT NOT NULL)`.
- `worker/runners.rs`: `Runner`, `create(c, label, max_runs) -> (Runner, pair_code)`, `pair(c, code, password, vault) -> token` (one-time, 15 min, atomic `UPDATE … WHERE pair_code_hash=? AND pair_expires_ms>?`), `by_token`, `record_poll`, `usable(now)` (not paused, not revoked, polled < 60 s, sandbox ok or `dev`, protocol in window, pinned CLI present).
- Front: `Bearer ghq_rk_<slug>_…` → `Caller::Runner` → `authorization: Runner <token>`, allowed on `runner/*` only; `POST runner/pair` passes without auth (the code is the credential).
- Worker: `RunnerCaller` extractor; routes `POST runners` (admin), `POST runner/pair`, `POST runner/poll` (records state, answers `{}` after ≤ 30 s while nothing is claimable).
- `agents.rs`: `run_on: Option<String>` (one label, `hosts::valid_label`), refused together with `hosts:` (the run's ssh config names server paths, S1 review), covered by `grants_beyond`.
- Scheduler: a queued run whose agent has `run_on` never starts on the server; the queue reason is "waiting for runner <label>".
- Tests: `run_on` parsing and `grants_beyond`; pairing (wrong, reused, expired, racing → one token); token scopes (runner token on `tasks` → 404/403, on `runner/poll` → 200); `run_on` run stays queued with the reason.

## S2b: Remote runs (`feat/runner-remote-runs`) – outline

- Board: runner picks like `hosts::Board` (`max_runs`, least busy, bound task first).
- `execute`/`start_chat` for a runner run: `Place::runner(home).dir(private, "runs/<run>").dir(task_dir, "tasks/<task>").dir(memory, "memory/<agent>")`; argv from `adapter.command(spec)` with the runner's CLI path; job = JSON `{run, kind, argv, env, workdir, files: {rel: base64}, repo: {url, branch, git_config}, task_files, memory_files, briefing}` kept in memory until fetched; `RemoteProcess` = `Process` whose stdout is a duplex fed by `POST runner/runs/{run}/events`, stdin forwarded as `input` control messages, `signal` queued as `{run, signal}`, `exit` resolved by `POST …/exit` (carrying stderr tail).
- Routes: `GET runner/jobs/{run}/bundle`, `POST runner/runs/{run}/events`, `POST runner/runs/{run}/exit`, `PUT runner/runs/{run}/files/{results|memory}/{path}?offset=`, all checked against the caller's runner and the run's current claim.
- Lost: a sweep every 10 s; no poll for 60 s with runs → `StopReason::HostLost` for its runs. A remote session ending without exit on a healthy runner → `Crashed`.
- Binding: `task_runners` set on the first runner run; every later run of that task (reviewer, mention, lead) goes there whatever its `run_on`; unbound when the task closes or the runner is revoked (inbox item).
- From the S1 review: a run token that comes through the front is valid only for a runner run (the front marks the request, the worker's `RunCaller` checks it), run tokens are exactly 64 hex characters, the bridge sends no redirects (`redirect::Policy::none()`) and maps 401 the same for `tools/list` and `tools/call`, `--url` is parsed at start (https except loopback), a remote run stores no pid (decide what marks "CLI started"), `Place::see` warns when a runner place leaves a path under the data dir unmapped.
- Restart: runs requeue as today; a poll that reports a run the server no longer runs gets a stop for it.
- Refusals: folder project → setup fails with an inbox item; protocol two versions behind or missing CLI → runner not usable (waits with reason).
- Tests with a scripted runner client in `scheduler.rs` tests (calls the router in-process): streams/stops/uploads; silent runner requeues without attempt; exit missing → `Crashed`; version window; reviewer on bound task; folder project refused; review-focus items 2–4; bundle contents (no other run's secrets, token file present, `@SERVER@` in mcp.json); unsandboxed runner gets nothing without `dev`.

## S3: Runner binary (`feat/runner-binary`) – outline

- `hyperhq runner [--config ~/hyperhq/runner.toml] [--no-sandbox]` in `crates/hyperhq/src/runner/` (`mod.rs` loop, `job.rs` run dir + clone + spawn, `upload.rs`).
- Startup: delete leftover `runs/*`; upload pending results/memory of task folders marked `pending-upload`; then poll.
- Per job: write files 0600 in a 0700 run dir, substitute `@SERVER@`, clone `repo.url` at `task/<id>` with `GITHUB_TOKEN` for `https://github.com/…`, spawn in a new process group, post events in ≤ 1 s batches, apply control messages, post exit, upload `results/` and memory, delete the run dir.
- 120 s without a successful poll → stop runs (SIGTERM, 10 s, SIGKILL), mark their folders `pending-upload`.
- E2E tests (`tests/e2e.rs`, `Stack` + `hyperhq runner --no-sandbox` + `fake-claude`, `dev = true`): run streams and its result file arrives in the task's `results/`; Stop button stops it; a `SIGSTOP`ped runner → run requeued without attempt, task waits; after `SIGCONT` the runner uploads before it takes work; without `dev` an unsandboxed runner gets no job.

## S4: Seatbelt and macOS build (`feat/runner-seatbelt`) – outline

- `run/sandbox.rs`: `pub struct MacPaths { home, run_dir, task_or_chat_dir, memory_dir, rw_paths, masks, toolchains }` and `pub fn seatbelt_profile(plan: &SandboxPlan, mac: &MacPaths) -> String` in the spec's rule order; sent in the bundle as `profile.sb`.
- Runner: `sandbox-exec -f profile.sb -D TMP=… -D CACHE=…`, env cleared to the run's env + `TMPDIR`/`CLAUDE_CODE_TMPDIR` in `runs/<run>/tmp` + `XCODE_XCCONFIG_FILE`; self-check at start (a write outside is refused, inside works) reported in `poll`; installed CLI versions reported; after the run, `admin` processes started in the run's window are ended unless a Screen Sharing session was active (then listed in the run log).
- Briefing: Xcode note (`swift build --disable-sandbox`) and "you have a screen" note for runner runs.
- CI: `ci.yml` macOS job (`cargo test -p hyperhq runner:: sandbox::` + a real `sandbox-exec` test, `#[cfg(target_os = "macos")]`); `release-please.yml` builds `aarch64-apple-darwin` + `HyperHQ Runner.app` with sha256.
- Linux tests: profile rule order (own dirs writable after the deny, other runs and token denied, masks after the allows).
- `hq-ios`: spikes 1, 2, 3, 5.

## S5: sudo (`feat/runner-sudo`) – outline

- Migration `034_runner_sudo.sql`: `sudo_requests (id, runner_id, run_id, command, reason, status, output, created_ms, decided_ms)` (approval rows reuse the inbox).
- MCP tool `request_sudo(command, reason)` (runner runs only) → approval → on approve the root helper fetches it (`POST runner/root/poll`, own token `ghq_rr_<slug>_…`), runs it as root in the run's workdir with a timeout, posts output; the tool call waits up to the approval timeout.
- "agents may sudo": runner setting; the root helper writes/removes `/etc/sudoers.d/admin-nopasswd`; `max_runs` forced to 1 (higher only with a warning flag).
- Tests: approve → output returned; deny → refusal; sudo on → `max_runs` 1; root token cannot poll jobs and vice versa.

## S6: Mac client (`feat/mac-client`) – outline

- `crates/hyperhq/src/mac/` (`#[cfg(target_os = "macos")]` for the commands, pure helpers testable everywhere): `setup` steps 1–9 of the spec, printed before they run and idempotent; `open`, `start`, `stop`, `pause`, `status`, `reset`, `upgrade`, `remove`, `sudo on|off`, `password`.
- Pinned Tart and Softnet releases with sha256; LaunchAgent plist for `tart run --no-graphics --suspendable --net-softnet-allow …`; keychain via `security`.
- Tests: fake `tart`, `ssh`, `security`, `sudo` scripts on `PATH` that log their argv (like `fake_ssh`); assert the command sequence of `setup` on a fresh state and on a re-run (skips done steps), `reset` asks before deleting folders with unpushed work, `remove --all`.
- `hq-ios`: spikes 4, 6 (optional), 7, 8, 9, 10; then the end-to-end check with a real `run_on` agent.

## S7: Runners page and docs (`feat/runners-page`) – outline

- `web/src/views/company/Runners.tsx` next to `Hosts.tsx`: list with state, last poll, current runs, protocol and CLI, "not ready" reasons, "no Softnet" warning; add (label, max runs) → pairing code; pause; revoke; sudo switch; "Show password"; "Open screen" (`vnc://admin@<VM IP>`, "works in a browser on that Mac").
- Docs per the spec's "Docs" section; `TODO.md`: item 7 done, new items (own IPSW image, Linux/Windows runners, Shortcuts, egress filter).
- Tests: vitest for the page (add shows code once, revoke asks first).
