# Remote Hosts Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Agents tied to SSH hosts (first a Mac with Xcode) by label; HyperHQ probes the hosts, starts such agents only while a host is usable, pauses their runs when it goes away, and sets a Mac up with one command and one paste.

**Architecture:** New module `worker/hosts.rs` (table, validation, in-memory `Board` with health and per-run picks, ssh files, key generation, probe loop). The scheduler claims hosts in `tick`/`start_chat`, writes the run's ssh dir in `process_setup` and releases hosts where the run's private dir is removed. API routes and a web page copied from connectors; a POSIX setup script for macOS in `ops/`.

**Tech Stack:** Rust (axum, rusqlite, tokio), the host's `ssh`/`ssh-keygen`, React 19 + vitest, POSIX `sh`.

**Spec:** `docs/superpowers/specs/2026-11-19-remote-hosts-design.md`

## Global Constraints

- Host names and labels: `[a-z0-9-]`, 1–32 chars. A host's name counts as one of its labels.
- `max_runs` ≥ 1, default 1. `port` default 22. Probe every 30 s, 15 s timeout per host, `ConnectTimeout 10` in the ssh config.
- Host lost = 2 failed probes in a row. Pausing never stops running runs.
- Private key: only in the vault as `HOST_KEY_<NAME>` (name upper-cased); never returned by a route; `HOST_KEY_*` is `worker_only`.
- Probe reads keys with `Who::SYSTEM` (no audit row); a run's read is audited like any run secret.
- Migration `030_hosts.sql`; shipped migrations are never edited.
- No new crates or npm packages. No changes to `web/src/views/Dashboard.tsx` (another session owns it).
- Code, comments, commits, docs in English; Conventional Commits; colours etc. only via CSS variables in `web/src/styles.css`.
- Done = `cargo test --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `pnpm test` and `pnpm typecheck` (in `web/`) pass.

## Review Focus

1. A host deleted or edited while runs use it: release and counts must not panic or leak; the run keeps the files it got. → test in Task 5 (`delete_host_while_running_keeps_run`).
2. A pending host (no `target`/`host_keys`) must never be probed or picked. → tests in Tasks 2 and 3.
3. One host carrying two labels an agent asks for: counted once in `in_use`. → test in Task 2.
4. A failed probe followed by a success resets the failure count (no stop on fail–ok–fail). → test in Task 2.
5. The pasted setup line with extra whitespace, CRLF or a leading prompt: parse finds the JSON line or reports a clear error. → test in Task 7.

---

### Task 1: Hosts table, validation, CRUD, worker-only key secrets

**Files:**
- Create: `crates/hyperhq/src/db/migrations/company/030_hosts.sql`, `crates/hyperhq/src/worker/hosts.rs`
- Modify: `crates/hyperhq/src/db/mod.rs` (append to `COMPANY_MIGRATIONS`), `crates/hyperhq/src/worker/mod.rs` (`pub mod hosts;`), `crates/hyperhq/src/worker/secrets.rs` (`worker_only`)

**Interfaces:**
- Produces:
  - `pub struct Host { name: String, target: Option<String>, port: u16 /*default 22*/, public_key: Option<String>, host_keys: Vec<String>, labels: Vec<String>, max_runs: u32 /*default 1*/, paused: bool }` (serde, `deny_unknown_fields`, defaults)
  - `pub fn validate(h: &Host) -> anyhow::Result<()>`; `pub fn save(c, &Host)`; `get(c, &str) -> Option<Host>`; `list(c) -> Vec<Host>`; `delete(c, &str, who: Who) -> bool` (also deletes `key_secret(name)` via `secrets::delete`)
  - `pub fn key_secret(name: &str) -> String` → `"HOST_KEY_" + upper(name)`
  - `impl Host { pub fn pending(&self) -> bool; pub fn has_label(&self, l: &str) -> bool }`

Table: `CREATE TABLE hosts (name TEXT PRIMARY KEY, config TEXT NOT NULL, updated_ms INTEGER NOT NULL);` with a header comment like `018_connectors.sql`.

- [ ] **Step 1: Write failing tests in `hosts.rs`**
  - `validate_rejects_bad_names_and_labels`: `"Mac"`, `""`, 33 chars, label `"x_y"` → Err; `"mac-mini"` with labels `["xcode"]` → Ok; `max_runs: 0` → Err; `target: Some("mac")` (no `@`) → Err; a `host_keys` line without a key type (`"AAAA"`) → Err.
  - `pending_until_target_and_host_keys`: `target: None` → `pending()`; both set → not pending.
  - `has_label_includes_name`: host `mac` labels `["xcode"]` → `has_label("mac")` and `has_label("xcode")`, not `"gpu"`.
  - `save_get_list_delete_round_trip`: save, `get` equal, `list` length 1, `delete` true, `get` None, and `delete` removed secret `HOST_KEY_MAC` that was put before.
  - In `secrets.rs` tests: `host_keys_are_worker_only`: `worker_only(c, "HOST_KEY_MAC")` true, `"HOSTKEY"` false.
- [ ] **Step 2: Run** `cargo test -p hyperhq hosts:: secrets::` → FAIL (module missing).
- [ ] **Step 3: Implement** the migration, `hosts.rs` items above, `worker_only` check `name.starts_with("HOST_KEY_")`. Host-key line rule: `"<type> <base64>"` where type starts with `ssh-` or `ecdsa-`; a leading host field (from `ssh-keyscan`) is stripped by `validate`'s caller in the API, not here.
- [ ] **Step 4: Run** the same command → PASS.
- [ ] **Step 5: Commit** `feat(hosts): hosts table and validation`

### Task 2: Board: health, pick, claim, probe outcome

**Files:** Modify `crates/hyperhq/src/worker/hosts.rs`

**Interfaces:**
- Consumes: `Host` (Task 1)
- Produces:
  - `#[derive(Clone, Debug, Default, Serialize)] pub struct Health { ok: Option<bool>, checked_ms: Option<i64>, last_ok_ms: Option<i64>, error: Option<String> }`
  - `pub enum Change { None, Lost, Back }`
  - `#[derive(Default)] pub struct Board` (std `Mutex` inside: health per host, failures per host, picks `run_id → Vec<(label, host)>`)
  - `Board::record(&self, host: &str, ok: bool, error: Option<String>, now: i64) -> Change` — `Lost` exactly on the 2nd consecutive failure, `Back` on ok after `ok != Some(true)`
  - `Board::health(&self, host) -> Health`; `in_use(&self, host) -> u32` (runs, deduplicated)
  - `Board::claim(&self, run_id: &str, hosts: &[Host], labels: &[String]) -> Option<Vec<(String, String)>>` — atomically pick + record
  - `Board::missing(&self, hosts: &[Host], labels: &[String]) -> Vec<String>` — labels `claim` could not serve now
  - `Board::picked(&self, run_id) -> Vec<(String, String)>`; `release(&self, run_id)`; `runs_on(&self, host) -> Vec<String>`
  - `Board::forget(&self, host)` (health and failures, on delete)

Pick rule: per label, usable = not pending, not paused, `health.ok == Some(true)`, has the label, `in_use < max_runs` (a host already chosen for an earlier label of this run is reused and not counted twice); prefer least `in_use`, then name.

- [ ] **Step 1: Failing tests**
  - `claim_needs_reachable_unpaused_host_with_room`: unknown health → None; `record ok` → Some(`[("xcode","mac")]`); second claim with `max_runs 1` → None; after `release` → Some; `paused: true` → None; pending host → None.
  - `claim_prefers_least_busy`: two hosts `a`,`b` with `xcode`, `max_runs 2`; claim r1 → `a`; claim r2 → `b`.
  - `two_labels_on_one_host_count_once`: host labels `["xcode","ios"]`, claim `["xcode","ios"]` → both map to `mac`, `in_use("mac") == 1`.
  - `missing_names_unserved_labels`: `missing(hosts, ["xcode","gpu"]) == ["gpu"]` with `mac` ok.
  - `lost_on_second_failure_only`: fail → `None`, fail → `Lost`, fail → `None`; ok → `Back`; fail, ok, fail → never `Lost`.
- [ ] **Step 2: Run** `cargo test -p hyperhq hosts::` → FAIL.
- [ ] **Step 3: Implement** `Board`.
- [ ] **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(hosts): health board and host picking`

### Task 3: ssh files, key generation, probe round

**Files:** Modify `crates/hyperhq/src/worker/hosts.rs`; test fixtures as scripts written in `tempfile` dirs inside the tests.

**Interfaces:**
- Consumes: `Host`, `Board`, `key_secret`, `secrets::Vault::{read, put}`
- Produces:
  - `pub fn write_ssh_dir(dir: &Path, entries: &[(String /*alias*/, Host, String /*private key*/)]) -> anyhow::Result<PathBuf /*config*/>` — dir 0700, `key-<host>` 0600, `known_hosts` lines `<host> <key line>`, one `Host <alias>` block per entry with: `HostName`, `User`, `Port`, `IdentityFile`, `IdentitiesOnly yes`, `HostKeyAlias <host>`, `UserKnownHostsFile`, `StrictHostKeyChecking yes`, `BatchMode yes`, `ConnectTimeout 10`, `ServerAliveInterval 15`
  - `pub async fn generate_key(keygen: &Path, tmp_root: &Path, comment: &str) -> anyhow::Result<(String /*private*/, String /*public*/)>` — `ssh-keygen -q -t ed25519 -N '' -C <comment> -f <tmp>/key`, temp dir removed in every case
  - `pub async fn probe_round(sched: &Arc<Scheduler>, ssh: &Path) -> anyhow::Result<()>` — lists non-pending hosts, reads keys with `Who::SYSTEM`, writes one ssh dir under `companies/<slug>/probe-<random>` (removed after the round), runs `ssh -F <cfg> <name> true` per host concurrently with a 15 s `tokio::time::timeout`, `Board::record` with the last stderr line (≤ 200 chars); `Lost` → `sched.stop_host_runs(name)` (Task 5), `Back` → `sched.poke()`
  - `pub async fn probe_loop(sched: Arc<Scheduler>)` — `probe_round(&sched, Path::new("ssh"))` every 30 s and when `sched.hosts_changed` (a `tokio::sync::Notify`, Task 5) fires; errors logged at most every 10 min like `gates::poll_loop`

- [ ] **Step 1: Failing tests**
  - `ssh_config_has_pinned_key_and_batch_mode`: write for alias `xcode`, host `mac` (`agent@mac.ts.net`, port 2222) → config contains `Host xcode`, `HostName mac.ts.net`, `User agent`, `Port 2222`, `HostKeyAlias mac`, `StrictHostKeyChecking yes`, `BatchMode yes`; `key-mac` mode 0600; dir mode 0700; `known_hosts` == `"mac ssh-ed25519 AAAA\n"`.
  - `generate_key_returns_pair_and_cleans_up` (skipped when `ssh-keygen` is not on PATH): public starts with `ssh-ed25519 `, private contains `OPENSSH PRIVATE KEY`, `tmp_root` empty afterwards.
  - `probe_round_records_and_skips_pending` (scheduler fixture, fake `ssh` script that exits 0 for `ok-host`, 255 with stderr `"Connection refused"` otherwise, and appends its args to a log): `ok-host` → `health.ok == Some(true)`; `down` → `Some(false)`, error `"Connection refused"`; pending host never in the log; no `secret.read` audit rows; no `probe-*` dir left.
- [ ] **Step 2: Run** `cargo test -p hyperhq hosts::` → FAIL.
- [ ] **Step 3: Implement.** `probe_round` needs `Scheduler::{hosts_board, vault, layout, poke, stop_host_runs}` — add stubs in Task 5's shape now if needed, filled in Task 5.
- [ ] **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(hosts): ssh files, key generation and probe`

### Task 4: `hosts:` in AGENT.md

**Files:** Modify `crates/hyperhq/src/worker/agents.rs` (`Front` `:37`, `front_from` `:97`, `validate` `:148`, `grants_beyond` `:415`), `crates/hyperhq/src/worker/scheduler.rs:251` (destructuring, if it breaks)

**Interfaces:** Produces `Front.hosts: Vec<String>` (serde like `secrets`).

- [ ] **Step 1: Failing tests** in `agents.rs`:
  - `hosts_field_parses_and_validates`: `hosts: [xcode]` → `front.hosts == ["xcode"]`; `hosts: [X]` → Err mentioning `hosts`.
  - extend `grants_beyond_catches_every_widening`: editor without `xcode`, new with `hosts: [xcode]` → true; current already had it → false.
- [ ] **Step 2: Run** `cargo test -p hyperhq agents::` → FAIL.
- [ ] **Step 3: Implement** (label rule from Task 1, reuse one `pub fn valid_label(&str) -> bool` in `hosts.rs`).
- [ ] **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(agents): hosts field in AGENT.md`

### Task 5: Scheduler and chats use hosts

**Files:** Modify `crates/hyperhq/src/worker/scheduler.rs`, `crates/hyperhq/src/worker/chat.rs`, `crates/hyperhq/src/run/outcome.rs`, `crates/hyperhq/src/run/briefing.rs:64`, `crates/hyperhq/src/worker/mod.rs:134`

**Interfaces:**
- Consumes: Tasks 1–4
- Produces on `Scheduler`: `pub(super) hosts: hosts::Board`, `pub hosts_changed: tokio::sync::Notify`, `pub fn hosts_board(&self) -> &hosts::Board`, `pub async fn stop_host_runs(&self, host: &str) -> usize`, `async fn drop_private(&self, run_id: &str)` (removes the private dir and `hosts.release(run_id)`; replaces the four `remove_dir_all(run_private_dir)` calls at `scheduler.rs:785`, `:1039`, `chat.rs:363`, `:439`)
- `StopReason::HostLost` → `Outcome::Interrupted` in `decide`; requeue trigger `resume_after_host_lost` when `report.stop == Some(HostLost)`; briefing arm `("resume_after_shutdown" | "resume_after_host_lost", _)`, text: "cut off (a restart, or a remote host that went away)".

Behaviour:
- `tick`: in the first `db.call` also load `hosts::list` and each queued run's agent `hosts` labels. A run with labels: `hosts.claim(run_id, …)`; None → `continue`; if the DB claim then returns false → `hosts.release(run_id)`.
- `stop_host_runs`: for each `runs_on(host)`: running map → `stop.send(Some(HostLost))`; else the chat session with that `run_id` → same.
- `process_setup`: `picked(run_id)` non-empty → read each host and its key (vault, the run's `Who` as for secrets), `write_ssh_dir(private/ssh, …)`, env `HYPERHQ_SSH_CONFIG`, `GIT_SSH_COMMAND=ssh -F <cfg>`, `RSYNC_RSH=ssh -F <cfg>`, prompt note: `"\n\nRemote hosts: {aliases}. Use them with ssh -F \"$HYPERHQ_SSH_CONFIG\" <alias> (scp -F likewise; git and rsync already use it). Work there only through these commands."` A picked host gone meanwhile → setup error (run fails setup, not panics).
- `chat_send` (new chat only): agent labels non-empty and `missing` non-empty → `Refused(format!("host {} is offline, paused or busy; try again later", labels))`. `start_chat`: after the run row, `claim`; None → treat as a setup failure (existing path).
- `worker/mod.rs`: `tokio::spawn(hosts::probe_loop(state.sched.clone()))` next to the gates loop.

- [ ] **Step 1: Failing tests** in `scheduler.rs` (existing fixture with fake-claude; set board health directly with `record`):
  - `host_run_waits_until_host_reachable`: agent `hosts: [xcode]`, host `mac` unknown → `tick` starts 0, run stays queued; `record(ok)` → `tick` starts 1.
  - `host_max_runs_holds_second_run`: two queued runs of two agents with `xcode`, `max_runs 1` → one starts; after the first finishes (`drop_private` released) the second starts.
  - `paused_host_is_not_picked`.
  - `host_lost_requeues_without_attempt`: running run on `mac`; `record` fail twice + `stop_host_runs("mac")` via `probe_round`'s path → run finished `interrupted`, a new queued run with trigger `resume_after_host_lost` and the same `attempt`.
  - `one_failed_probe_keeps_run` → still running.
  - `run_gets_ssh_config_and_env`: the fake-claude env dump contains `HYPERHQ_SSH_CONFIG` pointing into the private dir and the prompt contains `Remote hosts: xcode`; after the run the private dir is gone and `in_use("mac") == 0`.
  - `delete_host_while_running_keeps_run`: delete `mac` during a run → run ends normally, `release` no panic.
  - In `chat.rs` tests: `chat_refused_while_host_down` → `ChatError::Refused` containing `host xcode`.
  - In `outcome.rs` tests: `decide` with `stop: Some(HostLost)` → `Interrupted`.
- [ ] **Step 2: Run** `cargo test -p hyperhq scheduler:: chat:: outcome::` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace` → PASS.
- [ ] **Step 5: Commit** `feat(scheduler): gate runs on remote host health`

### Task 6: API

**Files:** Modify `crates/hyperhq/src/worker/api.rs` (routes near `:414`, handlers near the connector handlers `:3587`, `task_runs` `:2416`, `queued_runs` `:2452`, permission table near `:218`)

**Interfaces:**
- `GET /hosts` → `[{name, labels, paused, max_runs, status: "pending"|"unknown"|"ok"|"down", checked_ms, last_ok_ms, error, in_use}]`; admins (`ManageCompany`) also get `target, port, host_keys, public_key`.
- `PUT /hosts/{name}[?create=true]` body = `Host` without `public_key` (kept from the stored host); strips a leading host field from each `host_keys` line; 409 on create of an existing name; `hosts_changed.notify_one()`; audit `host.set`.
- `DELETE /hosts/{name}` → `hosts::delete` + `Board::forget`; audit `host.delete`.
- `POST /hosts/{name}/key` → creates a pending host if missing (labels from body `{labels}` default `[name]`), `generate_key(Path::new("ssh-keygen"), company tmp, "hyperhq-<slug>-<name>")`, `put` private as `key_secret(name)` (audited by the admin), stores `public_key`, returns `{public_key}`; audit `host.key`.
- `waiting_for_hosts: [label]` on queued runs in `GET /queue` and `GET /tasks/{id}/runs` (other runs: field absent).

- [ ] **Step 1: Failing tests** (api test helpers `call`/`call_as`):
  - `hosts_crud_audited_and_admin_only`: member PUT → 403; admin PUT create → 200, again → 409; GET as member lacks `target`, as admin has it; DELETE → 200 and audit has `host.set`, `host.delete`.
  - `host_key_route_never_returns_private_key` (skip without `ssh-keygen`): response has `public_key` starting `ssh-ed25519`, body has no `PRIVATE KEY`; secret `HOST_KEY_MAC` exists; GET shows `status: "pending"`.
  - `put_strips_keyscan_host_field`: `host_keys: ["mac.local ssh-ed25519 AAAA"]` stored as `"ssh-ed25519 AAAA"`.
  - `queued_run_shows_waiting_for_hosts`: agent with `hosts: [xcode]`, no host → `/queue` and `/tasks/{id}/runs` entries have `waiting_for_hosts == ["xcode"]`.
- [ ] **Step 2: Run** `cargo test -p hyperhq api::` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(api): remote host routes`

### Task 7: Web

**Files:**
- Create: `web/src/views/company/Hosts.tsx`, `web/src/views/company/Hosts.test.ts`
- Modify: `web/src/views/company/model.ts` (type `Host`), `web/src/router.ts` (`["hosts", "Remote hosts"]` in `ADMIN_SECTIONS`, Integrations group after `connectors`), `web/src/App.tsx:329`, `web/src/views/Company.tsx:14`, `web/src/api.ts` (`Run.waiting_for_hosts?: string[]`), `web/src/views/Task.tsx:50` (`queuedNote`), `web/src/views/Task.test.ts`

**Interfaces:**
- `export const setupCommand = (name: string, publicKey: string) => string` → `sudo sh ops/mac-host-setup.sh --name ${name} --key '${publicKey}'`
- `export const parseSetupLine = (text: string) => { name: string; target: string; port: number; host_keys: string[] } | { error: string }` — takes the last line that parses as JSON with `hyperhq_host === 1`.
- `HostsView`: list (status dot via existing tone classes, last contact, error, `in_use/max_runs`, pause toggle per row for admins), edit form (target, port, host keys textarea, labels, runs at once), "Add Mac" (name + labels default `xcode` → `POST /hosts/{name}/key` → command with copy button → paste field → filled form → `PUT`).
- `queuedNote`: due run with `waiting_for_hosts?.length` → `waiting for host ${labels.join(", ")}`.

- [ ] **Step 1: Failing tests**
  - `Hosts.test.ts`: `setupCommand("mac","ssh-ed25519 AAAA c")` exact string; `parseSetupLine` with a CRLF line after a shell prompt line → parsed; with `{"x":1}` → `{error}`; with extra spaces → parsed.
  - `Task.test.ts`: `queuedNote({...run, status:"queued", not_before_ms:0, waiting_for_hosts:["xcode"]}, 1)` → `"waiting for host xcode"`.
- [ ] **Step 2: Run** `cd web && pnpm test` → FAIL.
- [ ] **Step 3: Implement** (copy structure and hotkeys from `Connectors.tsx`).
- [ ] **Step 4: Run** `pnpm test && pnpm typecheck && pnpm build` → PASS.
- [ ] **Step 5: Commit** `feat(web): remote hosts page`

### Task 8: Mac setup script

**Files:** Create `ops/mac-host-setup.sh`

**Interfaces:** `sudo sh ops/mac-host-setup.sh --name <name> --key '<public key>' [--from <ip>] [--user hyperhq-agent]`; `--remove [--user …]`. Output: exactly one JSON line on stdout `{"hyperhq_host":1,"name":"…","target":"hyperhq-agent@…","port":22,"host_keys":["ssh-ed25519 …"]}`; progress on stderr.

Steps inside the script are fixed by the spec (Ops section): macOS + root check; `sysadminctl -addUser` with `openssl rand -base64 24` password if missing; `dscl . create /Users/<u> IsHidden 1`; `authorized_keys` = `restrict,pty[,from="<ip>"] <key>` (0600, `.ssh` 0700, owned by the user); `systemsetup -setremotelogin on` (on failure: say to turn on Remote Login in System Settings → General → Sharing and exit 1); `dseditgroup -o checkmember`/`edit -a` on `com.apple.access_ssh` only if that group exists; Xcode steps only if `xcode-select -p` points into an `.app`; address from `tailscale status --json` (`Self.DNSName` without trailing dot, via `/Applications/Tailscale.app/Contents/MacOS/Tailscale` or `tailscale` on PATH) else `$(scutil --get LocalHostName).local`; host key `/etc/ssh/ssh_host_ed25519_key.pub` (first two fields).

- [ ] **Step 1:** Write the script.
- [ ] **Step 2: Run** `sh -n ops/mac-host-setup.sh` and, if installed, `shellcheck -s sh ops/mac-host-setup.sh` → no findings. `sh ops/mac-host-setup.sh --name mac --key x` as non-root on this Mac → exits 1 with "run with sudo" before changing anything.
- [ ] **Step 3: Commit** `feat(ops): mac remote host setup script`

### Task 9: Docs and final verification

**Files:** Modify `ops/README.md` (new section "A Mac as remote host"), `docs/architecture.md` (§4 module map: `worker/hosts.rs`; §1 background loops: host probe 30 s; §6.2 host gate; §7 security: key handling, agent has the Mac user's rights; §8 new integration subsection), `docs/manual.md` (`hosts:` field, "waiting for host"), `TODO.md` (item 4 → done, pointing at this change; new item "Remote runner on macOS (agent runs on the host); first: sandbox on macOS"; follow-ups: dashboard queue reason for hosts, task binding to one host), `docs/HANDOFF.md` (state + the open Mac spike).

- [ ] **Step 1:** Write the docs (content per spec, Ops and docs section).
- [ ] **Step 2: Run** `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` and `(cd web && pnpm test && pnpm typecheck)` → all pass.
- [ ] **Step 3: Commit** `docs(hosts): remote hosts guide and architecture`
