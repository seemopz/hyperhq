# Remote hosts (SSH) – design

Date: 2026-11-19 · Branch: `feat/remote-hosts` · Replaces TODO "New" item 4 (remote worker, variant A).

## Intent

The owner wants agents that work on another machine, first of all a Mac with Xcode, while
HyperHQ keeps running on its Linux server. It must be easy to use: register the Mac once, tie an
agent to it, and the agent is only active while the Mac is reachable and only works there.

## Goals

- An admin registers SSH hosts in the UI: name, address, SSH key (a company secret), pinned host
  key, labels (e.g. `xcode`), how many runs may use it at once (default 1).
- An agent asks for labels in its AGENT.md: `hosts: [xcode]`. Its runs get a ready SSH config, so
  `ssh -F "$HYPERHQ_SSH_CONFIG" xcode` works inside the sandbox; `git` and `rsync` use it without
  flags.
- The worker probes every host every 30 s. A task of an agent whose label has no reachable host
  with a free slot stays queued and says why ("waiting for host xcode"); it starts by itself once
  a host is back. A live chat with such an agent is refused with the same reason.
- The hosts page shows each host as reachable / unreachable / unknown, with last contact and,
  for admins, the last error (it usually names the address).
- A host that goes away mid-run (lid closed, Wi-Fi lost) pauses the run instead of failing it:
  after two failed probes in a row (60–90 s) HyperHQ stops the run and requeues it without
  counting an attempt; once the host is back the task goes on (as after a restart: the briefing
  tells the agent it was cut off). A live chat on that host ends; the next message is refused
  with the reason until the host is back.
- Setting up a Mac is one command and one paste: "Add Mac" in HyperHQ makes the key pair on the
  server and shows a command with the public key; the owner runs it on the Mac with `sudo`; the
  script prepares everything and prints one line without secrets, which the owner pastes back.
  The private key never leaves the server.
- A pause switch per host: while the owner needs the Mac (presentation, battery), no new run or
  chat picks it; running ones go on. Tasks wait as for an unreachable host.

## Non-goals (this change)

- The agent process itself running on the Mac (remote runner). Next step, own TODO item; first
  open point: how to sandbox a run on macOS (no bubblewrap).
- Department/project grants for hosts (the `grants` table's `CHECK` would need a rebuild). The
  right to use a host comes from the AGENT.md field, guarded like `secrets:` (below).
- MCP tool `host_status`, Wake-on-LAN, offline/online notifications, per-command logging,
  resource figures, a setup script for the Mac. The dashboard's queue reasons (another session
  owns the dashboard) – follow-up.
- Setup docs for Linux hosts: the code is not Mac-specific, the guide is.

## Anti-goals

- An SSH key that reaches runs of agents not tied to that host, or that outlives the run.
- A probe that writes an audit entry every 30 s.

## Calls made without the owner (check these)

- A task stays bound to the host its first run got, per label (`task_hosts`, 2026-11-20): a retry
  or resumed session waits for that host instead of moving to another one with the label, since
  the files the previous run left are there. The binding ends when the host is deleted or no
  longer carries the label. Chats are not bound.
- The setup guide does not recommend "wake for network access": a login probe every 30 s could
  keep the Mac from sleeping. A sleeping or closed MacBook counts as unreachable, which is what
  the owner wants ("only active while the Mac runs"). Check the Mac's sleep during the spike.
- Rights come from the AGENT.md field (guarded like `secrets:`), not from department grants.
- A dedicated non-admin macOS user is the recommended setup. Whether the Simulator boots over
  SSH for a user without a GUI session while the owner works on the Mac is open; a 10-minute
  spike on the owner's MacBook (with the owner's go) settles the guide, not the code. The same
  spike tries watching the agent live: Screen Sharing into the agent user's own virtual session
  through an SSH tunnel to `localhost`; if it works, it goes into the guide. Until then the
  agent shows its work as screenshots / short clips (`simctl io … screenshot|recordVideo`).
- `--from <server IP>` is optional and only named in the guide: the worker does not know its
  Tailscale address reliably.
- `authorized_keys` uses `restrict,pty`: no port or socket forwarding. A later remote runner
  needs forwarding and changes this.
- A task that fails because the Mac sleeps; it must wait.

## Approaches considered

1. **Whole worker on another host, sockets over SSH (TODO variant A).** Moves every agent of the
   company, not one; also needs changes to `admin update` and the CLI path. Rejected: does not
   give "this agent on the Mac".
2. **Remote runner: the agent's CLI runs on the Mac.** Best for coding on the Mac (native
   Read/Edit), but needs HyperHQ, the CLI and a sandbox on macOS; 4–6 days. Deferred.
3. **Agent stays on the server, works on the host over SSH, HyperHQ gates on host health (chosen,
   "2+").** About 2.5 days with labels, per-host limit, pause switch, pause-on-loss and the Mac
   setup script; the host list and the health check are the base the remote runner
   reuses. Trade-off: the agent edits files on the Mac only through shell commands; builds and
   tests run there via `rsync` + `ssh … xcodebuild`.

Transport is plain OpenSSH. Tailscale SSH was checked and does not fit the future runner (it
forwards Unix sockets only under the login user's home, `/tmp` or `/run/user/<uid>`, always 0600;
tailscale/tailscale `ssh/tailssh`, PR #12081).

## Design

### Data

Migration `030_hosts.sql`: table `hosts` like `connectors` (`name TEXT PRIMARY KEY`, `config`
JSON). Config: `target` (`user@host`), `port` (default 22), `public_key` (the public half of
the host's key, to show the setup command again), `host_keys` (public host key lines, the host field of pasted
`ssh-keyscan` output stripped), `labels` (list), `max_runs` (≥ 1, default 1), `paused` (bool,
default false; probes go on while paused, so the page still shows reachability). Names and labels:
`[a-z0-9-]`, ≤ 32 chars. A host's name counts as one of its labels, so `hosts: [mac]` works
without labels.

Health lives in memory only (lost on restart, first probe within seconds): per host `ok`,
`checked_ms`, `last_ok_ms`, `error` (last stderr line, ≤ 200 chars).

### Module `src/worker/hosts.rs`

- CRUD like `connectors.rs` (`validate`, `save`, `get`, `list`, `delete`). A host without
  `target` or `host_keys` is *pending* (made by "Add Mac", script not run yet): never probed,
  never picked, shown as "waiting for setup".
- `generate_key(name)`: `ssh-keygen -t ed25519 -N '' -C hyperhq-<slug>-<name>` into a temporary
  0700 dir, the private key straight into the vault as secret `HOST_KEY_<NAME>` (audited
  `secret.write` by the admin), the public key into the host's config, the dir removed. Uses the
  host's `ssh-keygen` (package `openssh-client`, already needed for `ssh`); no new crate.
- `write_ssh_dir(dir, hosts)`: writes `config`, `known_hosts` and `key-<name>` (0600, dir 0700).
  One `Host` block per alias: `HostName`, `User`, `Port`, `IdentityFile`, `IdentitiesOnly yes`,
  `HostKeyAlias <name>`, `UserKnownHostsFile`, `StrictHostKeyChecking yes`, `BatchMode yes`,
  `ConnectTimeout 10`, `ServerAliveInterval 15`.
- `probe_loop`: every 30 s and right after a host is saved, `ssh -F <cfg> <name> true` per host,
  concurrently, 15 s timeout each. The probe reads the key with `Who::SYSTEM` (not audited, like
  the gate polls and the Nextcloud mirror) into a temporary 0700 dir under
  `companies/<slug>/` that is removed after each round. A host turning reachable pokes the
  scheduler. The ssh binary is a parameter so tests use a fake.
- The private key is always the secret `HOST_KEY_<NAME>` (name upper-cased), made by
  `generate_key`; there is no picking another secret. Every `HOST_KEY_*` secret counts as
  `worker_only` (`secrets::worker_only`): it never reaches a run as a plain secret file through
  `secrets:` or a grant, only as the key file of a run that picked that host. Deleting a host
  deletes its key secret.
- `pick(labels, health, in_use) -> Option<Vec<(label, host)>>`: for every requested label a
  reachable, not paused host with that label and `in_use < max_runs`; least busy first, then by
  name. An "ok" older than 90 s (three probe rounds) does not count.

### Agents

`hosts: Vec<String>` in `Front` (`worker/agents.rs`), same serde attributes as `secrets`; in
`front_from`, `validate` (label format) and `grants_beyond` (an editor cannot add a label it does
not have itself, exactly like `secrets`). Unknown labels are allowed (the host may come later);
the task then waits.

### Scheduler and chats

- `tick` (`scheduler.rs`): after the per-agent/pool checks, before `mark_running`, an agent with
  `hosts` needs `pick(...)`; `None` → skip the run this tick. The picked hosts are kept in an
  in-memory map `run_id → hosts` on the scheduler (counts for `in_use`), removed where the run's
  private dir is removed (task end, `fail_setup`, chat end). After a restart runs are requeued,
  so memory is enough.
- Host lost mid-run: the probe loop counts consecutive failures per host; at the second one, at
  least 20 s after the first (a save's extra round right after a regular one does not count), it
  stops every run in the map that uses this host with a new `StopReason::HostLost`
  (`run/outcome.rs`), which `decide` maps to `Outcome::Interrupted` like `Shutdown`: requeued, no
  attempt counted, trigger `resume_after_host_lost` (briefing note shared with
  `resume_after_shutdown`, worded for both); the requeued run then waits in `tick` like any other
  until the host is reachable again. Pausing a host does not stop running runs. A chat stopped
  this way just ends (outcome `interrupted`).
- `chat_send` (`chat.rs`): the same pick, made under the chats lock before the run row exists;
  `None` → `ChatError::Refused("host xcode is offline or busy")`, also when a task run took the
  last slot meanwhile.
- `process_setup`: with picked hosts, `write_ssh_dir(<private>/ssh, …)` (key read through the
  vault, audited like any secret a run gets), env `HYPERHQ_SSH_CONFIG`,
  `GIT_SSH_COMMAND=ssh -F <cfg>`, `RSYNC_RSH=ssh -F <cfg>`, and one line in the briefing naming
  the aliases and how to call them (`ssh -F "$HYPERHQ_SSH_CONFIG" xcode`, `scp -F …`).
  `-F` is needed because OpenSSH finds `~/.ssh` through the passwd home, not `$HOME`. The private
  dir is removed after the run as today, so the key does not outlive it.

### API and UI

- `GET /hosts` (members: name, labels, status, `in_use`; admins also the config),
  `PUT /hosts/{name}` (`?create=true` → 409 on an existing name), `DELETE /hosts/{name}`;
  `ManageCompany` for writes; audited as `host.set` / `host.delete`.
- `POST /hosts/{name}/key`: makes a pending host (if missing) and a fresh key pair (replacing an
  older one; the host's keys are cleared, so it is pending until the script ran again), returns
  the public key. With `?create=true` ("Add Mac") a taken name answers 409. The private key is
  never returned by any route.
- `GET /queue` and `GET /tasks/{id}/runs`: new field `waiting_for_hosts` (labels without a
  usable host right now) on queued runs.
- Web: `web/src/views/company/Hosts.tsx`, copied from `Connectors.tsx`, in the Integrations
  group of `ADMIN_SECTIONS`: list with status dot, last contact, error; form with name, address,
  port, host key (textarea), labels, runs at once; a pause
  switch in each list row (a `PUT` with `paused` flipped, audited like any change).
  "Add Mac": asks for a name and labels (default `xcode`), calls `POST /hosts/{name}/key`, shows
  the command `sudo sh ops/mac-host-setup.sh --name <name> --key '<public key>'` with a copy
  button and a field to paste the script's line; pasting fills `target`, `port` and `host_keys`
  in the form (parsed in the browser), saving is the normal `PUT`.
  `Task.tsx` `queuedNote`: "waiting for host xcode" when the run says so.

### Ops and docs

- `ops/mac-host-setup.sh` (POSIX `sh`, run with `sudo` from the owner's account on the Mac,
  idempotent): checks macOS and root; creates `hyperhq-agent` with `sysadminctl` (not admin,
  random password nobody needs, hidden from the login window); writes its `authorized_keys` with
  the given key, prefixed `restrict,pty` (no forwarding; agents need a shell, not tunnels) and
  `from="<ip>"` when `--from <server IP>` is given; turns on Remote Login and, if Remote Login is
  limited to listed users (`com.apple.access_ssh`), adds the agent user without changing who
  else may log in; if Xcode is installed: `xcodebuild -license accept`, `DevToolsSecurity
  -enable`, the user into `_developer`; address = the Tailscale DNS name if Tailscale runs, else
  `<LocalHostName>.local`; host key from `/etc/ssh/ssh_host_ed25519_key.pub`. Prints one JSON
  line `{"hyperhq_host":1,"name":…,"target":…,"port":22,"host_keys":[…]}`.
  `--remove` deletes the user and its home and says that Remote Login was left as it is.
  Screen Recording / Accessibility cannot be granted by a script (macOS privacy settings) and
  stay manual.
- `ops/README.md`, new section "A Mac as remote host": "Add Mac" → command → paste, what the
  script changes and `--remove`, `--from`, Screen Recording / Accessibility by hand only if the
  agent needs screenshots of the whole screen or clicks, the open GUI-session question (spike),
  nftables egress for `hq-<slug>` to the Mac's port 22.
- `docs/architecture.md`: module map, scheduler limits (§6.2), security (§7: the agent has every
  right of the Mac user; the key reaches only runs of agents with the label), integrations (§8).
- `docs/manual.md`: the `hosts:` field and what "waiting for host" means.
- `TODO.md`: item 4 replaced by this change; new item "Remote runner on macOS (agent runs on the
  host); first: sandbox on macOS".

## Testing

Unit tests: host validation, ssh config rendering, `pick` (labels, health, `max_runs`), AGENT.md
`hosts` parsing and `grants_beyond`; scheduler: a run waits while its host is unreachable,
starts once it is reachable, respects `max_runs`, skips paused hosts; a running run whose host
fails two probes is requeued without an attempt counted, one failed probe
does nothing; probe with a fake `ssh`; key generation stores the private key only in the vault
and returns only the public one; a pending host is never probed or picked; the setup script
passes `sh -n` (and `shellcheck` if installed); the web import parses the script's line; API CRUD + audit +
member view; chat refusal. `pnpm test` for the web part.

Not tested here: a real Mac over SSH (needs the owner's go to enable Remote Login on a Mac or a
test host), the Xcode workflow itself.

## Left to the builder

Exact UI wording and layout, the error text format, where in `tick` the agent's `Front` is at hand.
