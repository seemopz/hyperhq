# Remote runner on macOS – design

Date: 2026-11-20 · Branch: `vakium/mac-runner-design-a25045` · TODO item 7 ("Remote runner on
macOS"). Builds on remote hosts (#98, `2026-11-19-remote-hosts-design.md`).

## Intent

With #98 an agent reaches a Mac only through `ssh`, `rsync` and `xcodebuild` from the Linux
server; it cannot Read or Edit files there. The owner wants agents whose whole run happens on the
Mac: the `claude` CLI runs there, with native Read/Edit, Xcode and the Simulator. HyperHQ itself
stays on the server. Several runners may share one Mac (for example two HyperHQ instances, each
with its own company), and each is set apart from the others and from the owner the way companies
and runs are set apart on Linux: one OS user per runner, one sandbox per run.

## Goals

- An admin turns a registered Mac host into a runner host. An agent with `run_on: <label>` in its
  AGENT.md runs on such a host: CLI, tools, Read/Edit, builds and Simulator all on the Mac.
- Same behaviour as a local run for everything people see: live run log, silence and max-run
  timeouts, stop button, chats, approvals and questions over HyperHQ's MCP tools, results in the
  task's `results/`, usage and rate limits.
- One macOS user per runner (`hyperhq-<slug>`, the analogue of `hq-<slug>`), home 0700. Several
  runners on one Mac never see each other's files.
- Each run inside its own Seatbelt sandbox (`sandbox-exec`): it writes only its task folder, its
  agent's memory, its run directory and Xcode's per-user caches; it cannot read other runs'
  directories, tokens or secrets, nor connect to their MCP sockets.
- Waiting, pausing and host loss work as in #98: no reachable runner host → the task waits with a
  reason; a host lost mid-run → stopped and requeued without counting an attempt.
- Setup stays one command on the Mac: `mac-host-setup.sh --runner`.

## Non-goals (this change)

- Tart / Virtualization.framework VMs (see Approaches; possible later stage).
- `stdio` connectors on the Mac: their programs live on the server. `http` connectors work.
- Network egress filtering on the Mac (Linux has nftables outside HyperHQ). The run has the Mac's
  network; documented.
- Updating the Mac's `hyperhq` binary from the server. A version mismatch is shown with the
  command to run on the Mac.
- Binding a task to one runner host across runs (same known limit as #98).
- Folder projects (`project.folder`) on the Mac: the folder is shared by all tasks of the project
  and lives on the server. An agent with `run_on` refuses tasks of such projects with a clear
  reason (an inbox item, the run fails setup as for a missing secret vault). Repository projects
  work (below).
- Resuming CLI sessions on the Mac (`session: resume`): the CLI config dir is per run, as in the
  Linux sandbox, so the resume falls back to a fresh run.

## Anti-goals

- A run that can read another run's token, secrets or Claude credential on the Mac.
- Loosening the #98 SSH key, which server-side runs receive, to allow forwarding or other users.
- Run files (secrets, token, credential) that stay on the Mac after the run.
- A silent fallback to "no sandbox" on the Mac.

## Calls made without the owner (check these)

- **Secrets leave the server.** During a run the Claude credential, the run token and the agent's
  secret files sit in the run directory on the Mac (0600 in a 0700 home) and are deleted when the
  run ends, plus by a sweep at every runner start. #98's promise "the private key never leaves the
  server" still holds for the SSH key.
- **A runner user is not the #98 work user.** A Mac can be both a work host (`hyperhq-agent`,
  reached by server-side runs over SSH) and a runner host (`hyperhq-<slug>`), as two host
  records. Otherwise a server-side run with the #98 key could log in as the runner user outside
  any sandbox and read other runs' files.
- **Xcode's own sandboxes are off for runner users.** Any outer Seatbelt makes inner
  `sandbox-exec` calls fail (tested). The setup turns off SwiftPM's manifest and plugin
  sandboxes and Xcode's user-script sandboxing for the runner user only; the briefing tells the
  agent to use `swift build|test --disable-sandbox`. The outer per-run sandbox replaces them.
- **`~/Library/Developer` and `~/Library/Caches` are shared by the runs of one runner**
  (DerivedData, Simulator devices, SwiftPM caches): writable for every run, so builds stay fast
  and the Simulator works. A run could tamper with another run's DerivedData of the same runner.
  Accepted; runs of one runner belong to one company.
- **Mach services are open** (`(allow default)` base): the Simulator needs CoreSimulator, and
  those services act outside the sandbox. Seatbelt here guards files and sockets, not IPC.
- **The task folder is mirrored, not shared.** Pushed to the Mac before the run, pulled back
  after it (rsync, `--delete`, `.claude/` excluded both ways). While a run is on the Mac, the Mac
  copy is the truth; a file a person adds on the server during the run is lost at pull-back. Same
  for the agent's memory: two concurrent runs of one agent in different places → last pull wins.
  Chats are mirrored the same way (`chats/<id>`).
- **Work on the Mac is never thrown away.** A task whose files were not pulled back (host lost,
  worker restart) is bound to that host until they are: its next run waits for that host
  ("waiting for runner mac to return the task's files"), pulls first, then pushes. Nothing on the
  Mac deletes a task mirror the worker has not pulled.
- **A lost connection is not a crash.** An SSH session that ends without the runner's exit
  trailer is held until the probe decides (at most 90 s): host failing → `HostLost` (requeued, no
  attempt counted); host fine → `Crashed` (an attempt counted, so a broken runner cannot loop).
- **`git push` from the Mac** works as on the server: the agent uses its secret files
  (`GITHUB_TOKEN`); tools such as `gh` must be installed on the Mac (setup guide).
- Profiles are rendered on the server (testable on Linux CI), the Mac only applies them.
- `sandbox-exec` missing or failing its self-check → the runner host is "unhealthy", runs wait.
  No "off" mode on the Mac in this change.

## Open: who connects to whom

Research on other runners (side-session notes, "How other runners are built"): GitHub Actions,
Buildkite, Orchard/Tart, Coder and Claude Code's self-hosted runner all let the Mac dial out
(HTTPS long-poll / WebSocket / gRPC, lease plus heartbeat); only IDEs (VS Code Remote-SSH,
JetBrains Gateway) go in over SSH. This spec still describes SSH from the server. The tests
removed the main argument for dialling out (the Simulator works over SSH without a GUI session),
but two remain: Macs hardened like the owner's forbid the `-R` forwarding this design needs, and
a dial-out protocol has the heartbeat built in. To be decided by the owner before planning.

## Approaches considered

Research and test log: side-session notes `mac-runner-sandbox-research.md` (summary in
"Evidence" below).

1. **Agent user only, one run at a time per user.** Simplest, Xcode unchanged. Parallel runs on
   one user see each other's tokens and secrets; a detached child outlives `killpg`. Rejected as
   the only layer; it is the outer layer of the chosen design.
2. **Agent user per runner + Seatbelt per run (chosen).** The same split as Linux (OS user per
   company, bwrap per run). Costs: Xcode's inner sandboxes off; `sandbox-exec` is deprecated and
   "not a supported mechanism" per Apple DTS, but still works on macOS 27 and is used by Xcode's
   own build system, SwiftPM, Bazel, Codex CLI and Claude Code's sandbox runtime.
3. **Tart VM, fresh clone per run.** Strongest isolation, Simulator via auto-login. Rejected for
   now: at most 2 macOS VMs per Mac (framework limit and EULA), ~8 GB RAM each, Xcode image over
   60 GB, ~30 s start, license FSL-1.1 with a "Competing Use" clause, 1–2 days more.

App Sandbox was ruled out: `xcrun` refuses to run inside it and children inherit it.

## Evidence (tested on macOS 27.0.1, Xcode 27.2, iOS 26.5 runtime, 2026-11-21)

- `xcodebuild` of a SwiftPM package under an outer `(allow default)` profile fails
  (`sandbox_apply: Operation not permitted`); with `-IDEPackageSupportDisableManifestSandbox=YES
  -IDEPackageSupportDisablePluginExecutionSandbox=YES ENABLE_USER_SCRIPT_SANDBOXING=NO` it
  succeeds, also under a write-restricted profile.
- `swift build` fails under any outer profile, `swift build --disable-sandbox` succeeds.
- `simctl boot` and `simctl io … screenshot` work under the write-restricted profile.
- `claude --version` and `git commit` work under it; writes to `~` and reads of a denied path
  fail with EPERM.
- SBPL: the last matching rule wins (`deny subpath runs` then `allow subpath runs/r1` → own run
  readable, others not). Connecting to another run's Unix socket is refused only with an explicit
  `(deny network-outbound (remote unix-socket …))`.
- Profile paths must be real paths (`/private/var/folders/…`, not `/var/folders/…`).

Second round, 2026-11-21, on the owner's MacBook Air M4 (macOS 27.0.1), as a fresh non-admin
user `hyperhq-test` made by `mac-host-setup.sh`, over SSH from localhost, **with no GUI session
for that user** (`launchctl print gui/<uid>` fails):

- `simctl boot`, `bootstatus`, `io … screenshot` work; the screenshot shows the home screen.
- `xcodebuild test` of a SwiftPM package on an iOS 26.5 Simulator **under the Seatbelt profile**
  passes (1 test), once the profile allows `/dev/ptmx` and `^/dev/ttys[0-9]+$` (without them:
  "Pseudo Terminal Setup Error … Operation not permitted"). Writes to `~` and reads of the
  owner's home are refused.
- A real `claude -p` (haiku, stream-json) under a write-restricted profile: Write and Bash tools
  work and the sandbox refuses `ls ~/projects` and `touch ~/outside.txt`, but only with
  `CLAUDE_CODE_TMPDIR` inside the run dir: the CLI ignores `TMPDIR` and otherwise writes
  `/tmp/claude-<uid>/…` (EPERM, every Bash call fails). Run as the owner's user, not
  `hyperhq-test` (no CLI login there).
- SSH client killed: a remote process that prints keeps dying of SIGPIPE, but a **silent remote
  process survives**, re-parented to launchd (ppid 1). The Mac's `sshd` has `ClientAliveInterval`
  off, so after a real network loss (no RST) the session itself may live for hours: the runner's
  parent check alone does not fire.
- The owner's Mac has `/etc/ssh/sshd_config.d/100-agent.conf` with `AllowUsers agent@<ip>`,
  `AllowTcpForwarding no`, `AllowStreamLocalForwarding no`. `AllowUsers` lines append (sshd_config(5)),
  so a second file can allow the runner user; the forwarding settings take the first value
  read, so a later file cannot turn them back on. `mac-host-setup.sh` (#98) checks only
  `com.apple.access_ssh` and reported success although the login was refused.
- Not tested: an `.app` install/launch on the Simulator, a lid-close or Wi-Fi loss, two runner
  users at once, `-R` forwarding (forbidden on this Mac).

## Design

### Mac side

**User and layout.** `mac-host-setup.sh --runner --name <name> --key '<pub>' [--slug <slug>]`
creates `hyperhq-<slug>` (non-admin, hidden, like #98's user), home `chmod 700`, `umask 077` in
its shell profile, and under the home:

```
~/hyperhq/bin/hyperhq            macOS build, same version as the server
~/hyperhq/cli/<version>/         pinned claude CLI versions
~/hyperhq/xcode.xcconfig         ENABLE_USER_SCRIPT_SANDBOXING = NO
~/hyperhq/repos/<project>.git/   mirror of the project's bare repo (read-only for runs)
~/hyperhq/tasks/<task>/          mirror of the task folder (repo/, results/)
~/hyperhq/chats/<chat>/          mirror of a chat's working folder
~/hyperhq/memory/<agent>/        mirror of the agent's memory
~/hyperhq/runs/<run>/            the run's private dir: prompt.md, settings.json, mcp.json,
                                 token, env, secrets/, skills/, claude-config/, home/, tmp/,
                                 profile.sb, mcp.sock (forwarded), pgid
```

It also sets `defaults write com.apple.dt.Xcode IDEPackageSupportDisableManifestSandbox -bool
YES` and `IDEPackageSupportDisablePluginExecutionSandbox -bool YES` for that user (spike: do the
defaults reach `xcodebuild`, or must the runner pass the flags?), `xcodebuild -license accept`,
`DevToolsSecurity -enable`, `_developer` membership, and installs the `hyperhq` binary from the
GitHub release matching `--version`. `--remove` deletes the user as in #98.

The setup script must check `sshd -T -C user=<runner user>,host=<server>,addr=<ip>` (root) for
`allowusers`/`allowgroups`/`denyusers` and for `allowstreamlocalforwarding`, and stop with a clear
message when the runner user could not log in or forward; the owner's own hardening (as on the
test MacBook) is not overwritten.

**`authorized_keys`** of the runner user, one line:
`restrict,port-forwarding,command="~/hyperhq/bin/hyperhq runner" ssh-ed25519 … hyperhq-<slug>-<name>`.
The key is the host's `HOST_KEY_<NAME>` (worker-only, never given to a run). The forced command
means the key can do nothing but talk to the runner; `port-forwarding` is needed for the MCP
socket (`-R`). Spike: confirm that `restrict,port-forwarding` allows `-R` of a Unix socket
(`man sshd` only documents TCP for `permitlisten`) and whether `-L` must be closed as well.

**`hyperhq runner`** (new module `src/runner.rs`, macOS-only paths behind `cfg`), a dispatcher on
`$SSH_ORIGINAL_COMMAND`, every argument validated (run/task/agent ids `[a-z0-9-]`, paths only
under `~/hyperhq`):

- `version` → hyperhq version, installed CLI versions, `sandbox-exec` self-check result (a tiny
  profile that must deny a write). Used by the probe.
- `cli-install <version>` → the same installer code as `hyperhq admin cli-install`, into
  `~/hyperhq/cli/<version>`.
- `rsync --server …` → passed to `/usr/bin/rsync` only when every path argument lies under
  `~/hyperhq/{repos,tasks,chats,memory,runs}` (like rsync's `rrsync`).
- `run <run>` → reads `runs/<run>/env` (the run's complete environment; ssh passes none),
  deletes `.claude/` in the task folder and workdir, starts
  `sandbox-exec -f runs/<run>/profile.sb <claude> <args>` in a new process group with the
  environment cleared to that file plus `HYPERHQ_RUN=<run>`, `TMPDIR` and `CLAUDE_CODE_TMPDIR`
  both `runs/<run>/tmp` (the CLI ignores `TMPDIR`),
  `XCODE_XCCONFIG_FILE=~/hyperhq/xcode.xcconfig`; writes `pgid`; passes stdin, stdout and stderr
  through unchanged. The CLI arguments come from the worker (the same `ClaudeCli` adapter, with
  Mac paths) in a file `runs/<run>/argv`, never through the SSH command line. Two dead-man
  checks, because a silent process survives a vanished client (tested): every 2 s the parent pid
  (session gone), and a heartbeat from the worker (one empty line on a second channel every
  15 s, e.g. a separate `ssh … heartbeat <run>` writing to the runner's fifo; missing for 60 s →
  stop the group with SIGTERM, 10 s, SIGKILL). sshd's `ClientAliveInterval` is off by default
  and is the owner's setting, so the runner cannot rely on it. When the CLI exits it kills the group and every process of the user whose
  environment holds `HYPERHQ_RUN=<run>` (`KERN_PROCARGS2`, readable for the user's own
  processes), then writes one last stderr line
  `hyperhq-runner-exit {"code":…,"signal":…}` and exits with the CLI's code.
- `stop <run> <INT|TERM|KILL>` → signals the recorded group.
- `cleanup <run>` → deletes `runs/<run>`.
- `sweep [--keep <run>…] [--tasks <task>…]` → kills processes of runs not kept (by
  `HYPERHQ_RUN`), deletes their run dirs, and deletes task and chat mirrors not in the given
  live list (the worker passes every task it still has, pulled or not). The worker calls it at
  start (keep no runs) and the probe after a lost host came back (keep the runs it still has).
  Run dirs hold secrets and always go; task mirrors go only once the worker no longer needs them.

A child that clears `HYPERHQ_RUN` and detaches escapes the kill but not the sandbox: it keeps its
run's profile, whose run dir is deleted and which cannot read other runs. Recorded as a known
limit.

### The Seatbelt profile

`run/sandbox.rs` gets `seatbelt_profile(plan: &SandboxPlan, mac: &MacPaths) -> String` next to
`bwrap_args`, from the same `SandboxPlan` (task dir, memory dir, private dir, rw paths, masks,
MCP socket) with Mac paths. Shape, in this order (last match wins):

```
(version 1)
(allow default)
(deny file-write*)
(allow file-write* <task dir> <memory dir> <run dir> <rw paths>
                   ~/Library/Developer ~/Library/Caches
                   /private$(getconf DARWIN_USER_TEMP_DIR) /private$(getconf DARWIN_USER_CACHE_DIR)
                   /dev/null /dev/tty /dev/dtracehelper /dev/ptmx #"^/dev/ttys[0-9]+$")
(deny file-read* file-write* ~/hyperhq/runs ~/hyperhq/tasks ~/hyperhq/chats ~/hyperhq/memory
                             ~/hyperhq/repos ~/.ssh)
(allow file-read* file-write* <run dir> <task or chat dir> <memory dir> <rw paths>)
(allow file-read* ~/hyperhq/bin ~/hyperhq/cli/<version> ~/hyperhq/repos/<project>.git)
(deny file-write* <masks: task dir/.claude, workdir/.claude>)
(deny file-read* (regex #"^/Users/[^/]+/"))      ; other users' homes are 0750 group staff by default
(allow file-read* (subpath "~"))                  ; own home (the denies above still apply: rules
                                                  ; are re-ordered so the run-dir denies come last)
(deny signal)
(allow signal (target same-sandbox))              ; no killing other runs' processes of the same user
(deny network-outbound (remote unix-socket (subpath "~/hyperhq/runs")))
(allow network-outbound (remote unix-socket (literal "<run dir>/mcp.sock")))
```

What a run can still reach: read the system (`/Applications`, `/usr`, `/Library`), the runner
user's home except other runs' dirs and `~/.ssh`, `/tmp`; write only its own dirs, Xcode's caches
and temp; the network; Mach services, so the runner user's login keychain is reachable through
`securityd` (keep only signing material meant for every run of that runner there); the process
list of all users (`ps`). Other users' homes: on macOS they are `drwxr-x---` group `staff` and every
user is in `staff` (seen on the test MacBook: `/Users/agent`, `/Users/lehrling`, `/Users/user`), so
without the `/Users` rule a run could read their non-protected folders; the setup guide also
recommends `chmod 700` on every home. The exact rule order is the builder's; a macOS CI test pins
it (own home readable, other homes and other runs refused, signals to a process outside the
sandbox refused).

The two per-user temp/cache dirs are resolved by the runner on the Mac and put into the profile
through `sandbox-exec -D` parameters; everything else is rendered on the server.
`SandboxMode` gains `Seatbelt` for health reporting.

### Worker side

**Host and agent config.** The host config gets `runner: bool` (default false) and, from the
probe, the runner's version and self-check. `Front` (`worker/agents.rs`) gets
`run_on: Option<String>` (one label), validated like `hosts` and guarded by `grants_beyond`. A
runner host is never picked for `hosts:` (#98) and a work host never for `run_on`.

**Probe.** For a runner host the probe runs `ssh … version` instead of `true`. Reachable but
wrong version, missing CLI version or failed self-check → status "runner not ready: <reason>"
(the page shows the setup command to update); runs wait. A missing pinned CLI version triggers
`cli-install` once per version.

**Scheduler.** `tick` picks for `run_on` like for `hosts` (`Board::claim`, `max_runs`, pause,
health), waiting reason "waiting for runner <label>". `process_setup` and `write_mcp_config`
take a `Place` (`Local` or `Mac { host, home }`) and render every path the run sees (prompt
notes, `settings.json`, `autoMemoryDirectory`, `mcp.json`, `CLAUDE_CONFIG_DIR`, `HOME`,
secrets dir, skills dir, results dir) for that place. The `hyperhq` MCP server entry becomes
`~/hyperhq/bin/hyperhq mcp-stdio --socket <run dir>/mcp.sock --token-file <run dir>/token`;
`stdio` connectors are dropped with a `connector_missing` inbox item ("not available on runner
hosts"); `http` connectors stay. The briefing gets the Xcode note (`--disable-sandbox` for
`swift`).

**One run, in three phases** (new `worker/runner.rs`):

1. *Push*: if the task's last Mac run was not pulled back, pull first (see Calls). Write the
   private dir locally as today (plus `env`, `argv`, `profile.sb`), then
   `rsync -a --delete --exclude .claude/` the task (or chat) folder, the agent's memory, the
   private dir and, for a repository project, the bare repo (`repos/<project>.git`, no
   `--delete`: objects only grow) to the Mac through `ssh -F <worker cfg>`. The task clone's
   `.git/objects/info/alternates` names the server's bare repo, so it is excluded in both
   directions and the runner writes the Mac one (`~/hyperhq/repos/<project>.git/objects`) before
   the CLI starts. The worker's ssh config is the probe's
   (`write_ssh_dir` into a 0700 temp dir under `companies/<slug>/`, removed after the run).
2. *Run*: `supervise` spawns
   `ssh -F <cfg> -o ExitOnForwardFailure=yes -R <run dir>/mcp.sock:<worker mcp socket> <host> run <run>`
   instead of the CLI or bwrap. stdin carries the briefing (and chat messages), stdout the
   stream-json lines, stderr the tail plus the exit trailer, from which `RunReport.exit_code` and
   `.signal` are taken (no trailer: see "A lost connection is not a crash"). Watchdog, rate
   limits, events and progress are unchanged.
3. *Pull and clean up*: `rsync` back the task (or chat) folder and the memory (`--delete`,
   `.claude/` and the alternates file excluded), then `cleanup <run>`; the local private dir is
   removed as today. Whether the pull happened is stored on the run (new column), so the binding
   in "Work on the Mac is never thrown away" survives a worker restart. A failed pull leaves the
   server copy as it was until the host is back.

**Stopping.** `supervise` gets the stop action from the caller instead of calling `killpg`
directly: local runs keep `killpg`; Mac runs run `ssh … stop <run> <SIG>` with the same
SIGINT/SIGTERM/SIGKILL timing. After exit, the final leftover kill is the runner's job. If the
host is lost (#98's two failed probes), `StopReason::HostLost` as today; the runner's own
session check stops the CLI on the Mac once the connection is really gone, and `sweep` catches
the rest when the host comes back.

**Chats** (`chat.rs`) use the same path with `supervise_with_input`. A chat with a `run_on`
agent does not wait: no free runner → refused with the reason, as in #98.

**Restart.** Runs are requeued as today; at start the worker calls `sweep` on every reachable
runner host.

### Release and CI

- `release-please.yml`: a `macos-14` (arm64) job builds `hyperhq` for `aarch64-apple-darwin` and
  attaches `hyperhq-<version>-aarch64-apple-darwin.tar.gz` with a sha256; the setup script
  verifies it.
- `ci.yml`: a macOS job runs `cargo test -p hyperhq runner` and a real `sandbox-exec` test of a
  rendered profile (own dirs writable, another run's dir and socket refused, write to `~`
  refused).

### Docs

- `docs/architecture.md`: §7.1 boundary D on macOS (Seatbelt per run, runner user per
  instance), §7.2 table rows for runner hosts, the known limits above.
- `ops/README.md`: "A Mac as runner host": setup, update, `--remove`, the Xcode settings that are
  switched off and why, GUI session for the Simulator (after the spike).
- `docs/manual.md`: `run_on:`, "waiting for runner", what works differently on the Mac
  (connectors, network, Xcode sandboxes, resume).
- `TODO.md`: item 7 points to this spec; Tart VM stage and egress filter as new items.

## Testing

Linux unit tests: profile rendering (order; own dirs writable; other runs, `~/.ssh` denied;
masks after the allows; socket rules), path mapping for `Place::Mac`, `run_on` parsing and
`grants_beyond`, runner argument validation (ids, rsync paths), exit-trailer parsing, picking
runner vs work hosts. Scheduler tests with a fake `ssh` that runs `hyperhq runner` locally
without `sandbox-exec` (a test-only switch) against `fake-claude`: a run streams, stops, gets
its results pulled back, cleans up; a lost host requeues without an attempt and the next run
pulls before it pushes; a dropped session on a healthy host counts as `Crashed`; a task with a
pending pull waits for its host; a wrong runner version waits; a folder-project task is refused.
macOS CI: the real profile test above.

## Spike on the real Mac (owner, together with the pending #98 test)

1. Forced command + `restrict,port-forwarding`: `-R` of a Unix socket works, `-L` refused or
   harmless.
2. What `sshd` does with a no-pty session's processes when the client vanishes (lid closed,
   Wi-Fi off): does the runner's parent check fire?
3. ~~The Simulator over SSH without a GUI login~~ (works, see Evidence). Still open: an `.app`
   install and launch, two runner users with Simulators at once, a lid close mid-run.
4. ~~A real `claude -p` run and an iOS test on the Simulator under the profile~~ (work, with the
   pty rules and `CLAUDE_CODE_TMPDIR`).
5. Whether the Xcode `defaults` replace the command-line flags.

## Estimate

About 5–6 days: runner subcommand and profile 1.5, worker integration (place mapping, sync,
remote supervise, chat) 2, setup script, release and macOS CI 1, tests and docs 1. Plus the
spike on the Mac.

## Left to the builder

Exact names of the new files and types, the column that records a pending pull, the UI wording on the hosts page, where the `Place`
mapping lives, the rsync flags beyond those named, and how the runner reads `KERN_PROCARGS2`.
