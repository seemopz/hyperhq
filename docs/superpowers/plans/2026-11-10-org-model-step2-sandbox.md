# Org model step 2: mandatory sandbox and worker watchdog, Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** No production worker runs agents outside bubblewrap. A worker with `sandbox = "off"` refuses to start unless the config says `dev = true`, `/health` turns degraded when runs are not sandboxed, `install.sh` stops on a host where the sandbox does not work, and systemd restarts a worker whose scheduler stops ticking.

**Architecture:** One new config key (`dev`), checked once at worker start-up before anything is opened. The front's `/health` gains a `problems` list, so "degraded because of the sandbox" can be told apart from "worker down". The scheduler's tick loop sends `WATCHDOG=1` over systemd's notify socket after every successful tick, and the worker unit gets `WatchdogSec=60`. No new dependency: the notify protocol is one datagram on a Unix socket.

**Tech Stack:** Rust (axum, tokio, std `UnixDatagram`), POSIX sh, systemd.

**Spec:** `docs/superpowers/specs/2026-11-10-org-model-design.md` §11 ("Mandatory sandbox", "Single point of failure") and "Order of work" step 2. Base branch: `feat/single-company` (step 1, PR seemopz/hyperhq#12); cut the implementation branch `feat/mandatory-sandbox` from it, or from `main` once #12 is merged.

## Global Constraints
- New top-level config key: `dev` (bool, default `false`). Sandbox values stay `"off"` / `"bwrap"`; the default stays `off`, so a config without `sandbox` and without `dev` makes the worker refuse to start.
- The refusal is at worker start-up (fail closed, before the DB is opened). The front does not check `dev`.
- `/health` is degraded (503, `"status": "degraded"`) whenever the worker does not report `"sandbox": "bwrap"`, also with `dev = true`. The spec's "red" is this status; no UI shows `/health` today, so there is no UI change.
- No new crate (user rule: ask before adding dependencies).
- No compatibility with old instances or configs (owner, 2026-11-10).
- Code, comments, commits and docs in English; commits `type(scope): what`.
- Done = `cargo test --workspace`, `(cd web && pnpm test)`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- Do not edit `crates/fake-claude/fixtures/`, `target/`, `web/dist/`, `web/node_modules/`.

## Review Focus
1. **A server config that never mentions `sandbox`** (default `off`, no `dev`). The worker must exit non-zero with a message that names both fixes, not start unsandboxed. Covered by the e2e test in Task 1, which uses exactly such a config.
2. **`scripts/try-local.sh` waits for `curl -fs /health`.** With the sandbox off, `/health` now answers 503, so `-f` would make the script give up after 30 s. It must wait for any HTTP answer instead. Covered in Task 2, Step 6.
3. **A worker whose `/health` has no `sandbox` field, or an unknown value.** It must count as unsandboxed (fail closed), not as healthy. Covered by `health_degraded_when_sandbox_is_not_bwrap` in Task 2.
4. **A `claude_bin` installed under the data directory** (e.g. `/var/lib/hyperhq/bin/claude`): `cli_install_dir` would then mount `/var/lib/hyperhq` read-only into every run, including `company.db` and `secret.key`. Such a path must be dropped. Covered in Task 3.
5. **`NOTIFY_SOCKET` in the abstract namespace** (`@…`, used by some container managers). The ping must reach it, or systemd kills a healthy worker every 60 s. Covered by a Linux-only test in Task 4.

Known, accepted consequence: on a `dev = true` instance `/health` is never 200, so `hyperhq admin update` there always rolls back. `admin update` is for servers, which run `bwrap`.

---

### Task 1: `dev` config key, worker refuses `sandbox = "off"` without it

**Files:**
- Modify: `crates/hyperhq/src/config.rs` (field next to `sandbox`, l.36-39; new method; tests module)
- Modify: `crates/hyperhq/src/worker/mod.rs` (`run`, l.50-52)
- Modify: `crates/hyperhq/tests/support/mod.rs` (config text, l.61)
- Test: `crates/hyperhq/tests/e2e.rs`
- Modify: `scripts/dev-stack.sh`, `scripts/try-local.sh` (heredoc config), `ops/hyperhq.toml.example` (comment above `sandbox`, l.6), `ops/README.md` (Install step 1, l.44), `docs/architecture.md` (§6.4 l.578-580, §7.2 l.701-703), `docs/manual.md` (l.832)

**Interfaces:**
- Produces: `Config::dev: bool`; `Config::check_sandbox(&self) -> anyhow::Result<()>`.

- [ ] **Step 1: Write the failing unit test** in `config.rs` tests:

```rust
#[test]
fn sandbox_off_needs_dev() {
    let base = "data_dir='/d'\nrun_dir='/r'\n";
    let c: Config = toml::from_str(base).unwrap();
    assert!(!c.dev);
    let e = format!("{:#}", c.check_sandbox().unwrap_err());
    assert!(e.contains("sandbox = \"bwrap\"") && e.contains("dev = true"), "{e}");
    let c: Config = toml::from_str(&format!("{base}dev = true")).unwrap();
    assert!(c.check_sandbox().is_ok());
    let c: Config = toml::from_str(&format!("{base}sandbox = \"bwrap\"")).unwrap();
    assert!(c.check_sandbox().is_ok());
}
```

- [ ] **Step 2: Write the failing e2e test** `worker_refuses_to_run_unsandboxed_without_dev` in `tests/e2e.rs`: write a config with only `data_dir` and `run_dir` (both inside a `tempfile::tempdir_in("/tmp")`) and run `hyperhq --config <it> worker --company lab` via `support::hyperhq_bin()` with `.output()`. Assert `!status.success()` and that stderr contains `dev = true`.

- [ ] **Step 3: Run both to verify they fail**

Run: `cargo test --workspace -- sandbox_off_needs_dev worker_refuses_to_run_unsandboxed_without_dev`
Expected: compile error (`no field dev`, `no method check_sandbox`).

- [ ] **Step 4: Implement**
  - `config.rs`: `#[serde(default)] pub dev: bool`, doc comment: "A development machine: allows `sandbox = \"off\"`. Never set on a server." Update the `sandbox` doc comment: "`bwrap` on servers; `off` only together with `dev = true`."
  - `check_sandbox`: `Err` when `sandbox == SandboxMode::Off && !dev`, message: `sandbox is off: agent runs would not be isolated from each other or from company.db and secret.key. Set sandbox = "bwrap" (run ops/spikes/sandbox-check.sh first), or dev = true on a development machine`.
  - `worker::run`: `cfg.check_sandbox()?;` right after `validate_slug`, before `open(...)`. In the `SandboxMode::Off` arm the existing warn stays.

- [ ] **Step 5: Give every unsandboxed config `dev = true`**
  - `tests/support/mod.rs` l.61: insert `dev = true\n` before `{extra}` (`extra` may open a `[limits]` table).
  - `scripts/dev-stack.sh` and `scripts/try-local.sh`: `dev = true` in the heredoc before `[front]`, with the comment `# No bubblewrap on macOS: agents are not isolated (never on a server).`

- [ ] **Step 6: Run the tests**

Run: `cargo test --workspace`
Expected: PASS, including both new tests (all e2e stacks now start with `dev = true`).

- [ ] **Step 7: Docs**
  - `ops/hyperhq.toml.example` l.6: `# Required on servers. sandbox = "off" is refused unless dev = true (development machines only).` Do not add a `dev` line to the example (the parse test uncomments every commented setting).
  - `ops/README.md` l.44: drop "otherwise set `sandbox = "off"` …"; say a worker with the sandbox off does not start, and the host must be fixed (Task 5 makes `install.sh` run this check).
  - `docs/architecture.md` §6.4 and §7.2: `sandbox = "off"` needs `dev = true`, the worker refuses otherwise (`Config::check_sandbox`).
  - `docs/manual.md` l.832: "Each run is sandboxed with bubblewrap; only development setups run without it."

- [ ] **Step 8: Commit**

```bash
git add crates/hyperhq/src/config.rs crates/hyperhq/src/worker/mod.rs crates/hyperhq/tests scripts ops docs/architecture.md docs/manual.md
git commit -m "feat(worker): refuse sandbox off unless dev = true"
```

---

### Task 2: `/health` is degraded without the sandbox and says why

**Files:**
- Modify: `crates/hyperhq/src/front.rs` (`health`, l.682-737; tests `fake_worker` ~l.1089, `health_*` l.1906-1937)
- Modify: `crates/hyperhq/tests/support/mod.rs` (`wait_healthy`, l.155)
- Modify: `crates/hyperhq/tests/e2e.rs` (l.36-38), `crates/hyperhq/tests/paperclip_regressions.rs` (`health_shows_a_missing_worker_and_scheduler_progress`, l.291-308)
- Modify: `scripts/try-local.sh` (readiness loop), `ops/README.md` (acceptance checklist l.92), `docs/architecture.md` (§9.5)

**Interfaces:**
- Produces: front `/health` JSON gains `"problems": [..]`, always present (empty when `ok`). Values, in this order: `"no_company"`, `"worker_unreachable"`, `"scheduler_stale"`, `"worker_unlinked"`, `"sandbox_off"`. Status is 200 only when the list is empty.

- [ ] **Step 1: Write the failing unit tests** in `front.rs` tests. Give the stand-in worker its health JSON as a parameter: `fake_worker_health(path, health: Value)`, which `fake_worker(path, healthy)` calls with its current JSON plus `"sandbox": "bwrap"`.

```rust
#[tokio::test]
async fn health_degraded_when_sandbox_is_not_bwrap() {
    for sandbox in [json!("off"), json!(null)] {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker_health(st.cfg.worker_socket("one"), json!({"last_tick_ms": now_ms(), "front_linked": true, "sandbox": sandbox}));
        let (s, h) = send(public_router(st), "GET", "/health", "").await;
        assert_eq!((s, h["problems"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!(["sandbox_off"])), "{h}");
    }
}
```

Extend the existing tests: `health_degraded_when_worker_down` asserts `problems == ["worker_unreachable"]`, then `[]` with status 200; `health_degraded_when_scheduler_stalls` asserts `["scheduler_stale"]`; `health_without_company` asserts `["no_company"]`.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p hyperhq --lib front::tests::health`
Expected: FAIL (`problems` is null; sandbox `off` still gives 200).

- [ ] **Step 3: Implement** in `front.rs` `health`: replace the `ok` bool with `let mut problems: Vec<&'static str>`, push one entry per failed condition (an unreachable worker pushes only `worker_unreachable`), add `v["sandbox"] != "bwrap"` → `"sandbox_off"`, set `ok = problems.is_empty()`, and add `"problems"` to the response. The early `instance db` error response stays as it is.

- [ ] **Step 4: Adapt the stack tests to sandbox-off stacks**
  - `support::wait_healthy`: wait until `/health` answers and its `problems` contains nothing but `"sandbox_off"` (rename the wait label to `front /health, only sandbox_off`).
  - `e2e.rs` l.36: expect 503, `problems == ["sandbox_off"]`, `worker.reachable == true`, `worker.sandbox == "off"`.
  - `paperclip_regressions.rs`: first check becomes 503 with `problems == ["sandbox_off"]` and a fresh `tick_age_ms`; after `stop_worker`, `problems` contains `"worker_unreachable"`.

- [ ] **Step 5: Run the tests**

Run: `cargo test --workspace`
Expected: PASS.

- [ ] **Step 6: Fix `try-local.sh` readiness.** The loop `until curl -fs -o /dev/null …/health` becomes "until curl gets any HTTP answer": `[ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$port/health")" != 000 ]`. Check: `sh -n scripts/try-local.sh`; then start `sh scripts/dev-stack.sh` in the background and confirm `curl -s localhost:8470/health` shows `"problems":["sandbox_off"]`, then stop it.

- [ ] **Step 7: Docs**
  - `docs/architecture.md` §9.5: 200 needs the sandbox too (`"sandbox": "bwrap"`); document `problems` and its five values.
  - `ops/README.md` l.92: the checklist line also expects `problems: []`.

- [ ] **Step 8: Commit**

```bash
git add crates/hyperhq/src/front.rs crates/hyperhq/tests scripts/try-local.sh ops/README.md docs/architecture.md
git commit -m "feat(front): report sandbox off as degraded, list health problems"
```

---

### Task 3: Nothing that contains `company.db` or `secret.key` is mounted into a run

The existing test (`run/sandbox.rs`, `bwrap_argv_mounts_only_the_plan`) checks path strings, so a mounted *parent* of the company dir would pass it. The static read-only mounts come from `worker::run` (l.99-110): the hyperhq binary, `data_dir/cli` and `cli_install_dir(claude_bin)`. The last one is `claude_bin`'s grandparent, so a `claude_bin` under the data dir mounts the whole company. Project folders and connector programs are already guarded (`workspace.rs:95`, `scheduler.rs:444`).

**Files:**
- Modify: `crates/hyperhq/src/run/sandbox.rs` (test l.123-158)
- Modify: `crates/hyperhq/src/worker/mod.rs` (`ro_paths` l.101-108; new fn next to `cli_install_dir`, l.184; tests)

**Interfaces:**
- Produces: `fn safe_ro_paths(paths: Vec<PathBuf>, company_dir: &Path) -> Vec<PathBuf>` in `worker/mod.rs` (private).

- [ ] **Step 1: Tighten the existing test** in `sandbox.rs`: replace the string check on `--ro-bind-try` with an ancestor check over every mount source (`--bind` and `--ro-bind-try`): for `company.db` = `/var/lib/gh/companies/home/company.db` and `secret.key` = `/var/lib/gh/companies/home/secret.key`, `assert!(!secret.starts_with(src))`. Keep its other asserts. It passes as it stands; it is the regression guard.

- [ ] **Step 2: Write the failing test** in `worker/mod.rs`:

```rust
#[test]
fn ro_paths_never_expose_the_company_dir() {
    let d = tempfile::tempdir().unwrap();
    let data = d.path().join("data");
    let company = data.join("companies/lab");
    let (cli, usr) = (data.join("cli"), d.path().join("usr"));
    for p in [&company, &cli, &usr] { std::fs::create_dir_all(p).unwrap(); }
    let kept = safe_ro_paths(vec![data.clone(), company.clone(), cli.clone(), usr.clone(), d.path().to_owned()], &company);
    assert_eq!(kept, [cli, usr]);
}
```

- [ ] **Step 3: Run to verify it fails**

Run: `cargo test -p hyperhq --lib ro_paths_never_expose_the_company_dir`
Expected: compile error (`safe_ro_paths` not found).

- [ ] **Step 4: Implement `safe_ro_paths`**: keep a path only if `company_dir` does not start with it, return kept paths as given, and compare canonical paths where they exist (`canonicalize().unwrap_or(original)` on both sides; macOS tempdirs sit behind `/private`). Each dropped path gets `tracing::warn!(path, "not mounted into runs: it contains the company's data")`. Wrap the `ro_paths` array in `worker::run` with it.

- [ ] **Step 5: Run the tests**

Run: `cargo test --workspace`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/hyperhq/src/run/sandbox.rs crates/hyperhq/src/worker/mod.rs
git commit -m "fix(sandbox): never mount a path that contains the company's data"
```

---

### Task 4: systemd watchdog, pinged by the scheduler tick

**Files:**
- Create: `crates/hyperhq/src/sdnotify.rs`; add `pub mod sdnotify;` to `crates/hyperhq/src/lib.rs`
- Modify: `crates/hyperhq/src/worker/scheduler.rs` (`run_loop`, l.1159-1193)
- Modify: `ops/systemd/hyperhq-worker@.service`
- Test: `crates/hyperhq/tests/e2e.rs`
- Modify: `docs/architecture.md` (scheduler row l.291 and §9.5), `ops/README.md` (acceptance checklist)

**Interfaces:**
- Produces: `pub fn sdnotify::watchdog() -> std::io::Result<()>` (sends `WATCHDOG=1`; `Ok(())` and nothing sent when `NOTIFY_SOCKET` is unset); `fn send(socket: &std::ffi::OsStr, msg: &[u8]) -> std::io::Result<()>` (private; a leading `@` means the Linux abstract namespace, on other systems that is an `Unsupported` error).

- [ ] **Step 1: Write the failing unit tests** in `sdnotify.rs`:
  - `sends_to_a_path_socket`: bind a `std::os::unix::net::UnixDatagram` at `tempdir/n.sock`, call `send(path, b"WATCHDOG=1")`, `recv` returns exactly `WATCHDOG=1`.
  - `#[cfg(target_os = "linux")] sends_to_an_abstract_socket`: bind with `UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name)?)` (`std::os::linux::net::SocketAddrExt`; name `hyperhq-test-<pid>`), `send("@<name>", …)`, same assert.

- [ ] **Step 2: Write the failing e2e test** `worker_pings_the_systemd_watchdog` in `tests/e2e.rs`: `Stack::start("")`, `s.stop_worker()`, bind a `UnixDatagram` at `s.dir.path().join("notify.sock")` with a 10 s read timeout, spawn `hyperhq --config <s.config> worker --company lab` with `PATH=/usr/bin:/bin` and `NOTIFY_SOCKET=<that path>` (as `Stack::spawn` does, plus the variable), push it into `s.workers` for clean-up, and assert the first datagram is `WATCHDOG=1`.

- [ ] **Step 3: Run to verify they fail**

Run: `cargo test --workspace -- sdnotify worker_pings_the_systemd_watchdog`
Expected: compile error, then (after a stub) a timeout in the e2e test.

- [ ] **Step 4: Implement `sdnotify.rs`** with std only: `UnixDatagram::unbound()?`, then `send_to(path)` for a path, or `send_to_addr(&SocketAddr::from_abstract_name(rest)?)` for `@rest` under `cfg(target_os = "linux")`.

- [ ] **Step 5: Ping from `run_loop`.** After `ticked` is computed: if it is `Ok`, call `crate::sdnotify::watchdog()` and map an error to `anyhow!("watchdog notify failed: {e}")`. Add that result to the array that is logged at most once a minute. A failing tick sends no ping, the same rule as `last_tick_ms`: a broken database ends in a restart after 60 s.

- [ ] **Step 6: Run the tests**

Run: `cargo test --workspace`
Expected: PASS.

- [ ] **Step 7: Unit file.** In `hyperhq-worker@.service`, after `RestartSec=5`:

```ini
# The scheduler pings systemd after every successful tick (tick_ms, default 1 s). A worker whose
# tick hangs or keeps failing for 60 s is killed and restarted (Restart=on-failure).
WatchdogSec=60
NotifyAccess=main
```

`Type=exec` stays; `ExecStart` runs hyperhq directly, so the worker is the main PID that `NotifyAccess=main` accepts.

- [ ] **Step 8: Docs**: `docs/architecture.md` scheduler row and §9.5 (the watchdog next to `tick_age_ms`); `ops/README.md` acceptance checklist: `systemctl show hyperhq-worker@<slug> -p WatchdogUSec` → `1min`.

- [ ] **Step 9: Commit**

```bash
git add crates/hyperhq/src/sdnotify.rs crates/hyperhq/src/lib.rs crates/hyperhq/src/worker/scheduler.rs crates/hyperhq/tests/e2e.rs ops docs/architecture.md
git commit -m "feat(worker): systemd watchdog pinged by the scheduler tick"
```

---

### Task 5: `install.sh` stops when the sandbox check fails

**Files:**
- Modify: `ops/install.sh` (after `usermod --append --groups hyperhq-sock hyperhq`, l.37, before anything is installed)
- Modify: `ops/README.md` (Install step 1, l.44)

- [ ] **Step 1: Run the check in `install.sh`** as the `hyperhq` user (it exists from the line before; any unprivileged system user tests the same hardening):

```sh
# Production runs agents only inside bubblewrap (spec §11): stop before installing anything.
if ! sh "$here/spikes/sandbox-check.sh" hyperhq; then
    echo "the sandbox check failed: fix the host (ops/README.md, Install) and run install.sh again" >&2
    exit 1
fi
```

- [ ] **Step 2: Verify the syntax**

Run: `sh -n ops/install.sh` (and `shellcheck ops/install.sh ops/spikes/sandbox-check.sh` if installed)
Expected: no output.

- [ ] **Step 3: Docs.** `ops/README.md` Install: `install.sh` runs `ops/spikes/sandbox-check.sh` itself and stops if it fails (usual fixes: `apt install bubblewrap`, `kernel.apparmor_restrict_unprivileged_userns=0`; background in `docs/spikes/sandbox.md`). Step 1 of "Then, once" becomes that note instead of a manual step.

- [ ] **Step 4: Commit**

```bash
git add ops/install.sh ops/README.md
git commit -m "feat(ops): install.sh fails when the sandbox check fails"
```

---

### Final verification

- [ ] `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`: no output, exit 0.
- [ ] `cargo test --workspace`: all pass.
- [ ] `(cd web && pnpm test)`: passes (web is unchanged; part of "done").
- [ ] `sh -n scripts/dev-stack.sh scripts/try-local.sh ops/install.sh`: exit 0.

### Manual checks on `lab` (owner, after merge; not possible on macOS)

1. `sudo sh ops/install.sh` prints `RESULT: sandbox feasible` and finishes.
2. `curl -s localhost:8470/health` → 200, `problems: []`, `worker.sandbox: "bwrap"`.
3. `systemctl show hyperhq-worker@lab -p WatchdogUSec` → `1min`. Then `kill -STOP $(systemctl show -p MainPID --value hyperhq-worker@lab)`: within ~60 s the journal shows `Watchdog timeout` and the worker restarts.
4. `systemctl restart hyperhq-worker@lab` during a running task: the drain (up to 120 s) is not cut short by the watchdog (systemd stops the watchdog while a unit is stopping).
