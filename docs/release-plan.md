# Release plan: running HyperHQ on Linux, macOS and Windows

Status: decided 2026-11-08 for phase 1; phase 2 waits for the spike in
`ops/spikes/docker-sandbox-check.sh`. Background: `docs/architecture.md` §1 (processes, OS users),
§6.4 (sandbox plan), §7.2 (what a run can reach), §9 (operations).

## Decision

1. **Linux is the only runtime with isolation.** The bubblewrap sandbox per run stays the single
   isolation mechanism, with one OS user per company (`wb-<slug>`). macOS and Windows get no
   sandbox of their own: they run HyperHQ on a Linux kernel (a container's VM or WSL2).
2. **Servers: native install**, as today: `ops/install.sh`, systemd units, nftables per company
   user, updates with `admin update`.
3. **Phase 1 (now): one dedicated Debian 13 VM, native install.** The owner uses HyperHQ in
   production on their own server first and finds improvements through real use. The host's
   specifics (VMID, address, access) live in the owner's infrastructure repo, not here.
4. **macOS is a development machine in phase 1**: `scripts/try-local.sh`, unsandboxed, for UI and
   code changes only. It stays labelled as such and never becomes a supported production mode.
5. **Phase 2 (later, for other users): an official OCI image** that runs the same Linux stack,
   sandbox included, in Docker/OrbStack on macOS, Docker Desktop on Windows and Docker on Linux.
   **Windows** also has the native path: the Linux install inside WSL2. Whether bwrap works in a
   container, and with which options, is the one open technical question (below).

## Why

- Without the sandbox (`sandbox = "off"`), every run can read `company.db` and `secret.key` and
  so all company secrets. A release that is only safe on one OS is fine; a release that is
  silently unsafe on two is not.
- One isolation mechanism means one set of tests and one threat model. A second sandbox
  (`sandbox-exec` on macOS, AppContainer on Windows) would double that work for platforms that
  can run a Linux kernel anyway.
- The native server path already exists and is tested; phase 1 needs no new code.

Rejected:

| Option | Why not |
|---|---|
| One OS user per agent | The worker would need setuid/root power to start runs as other users, and it would still not separate two tasks of the same agent. The per-run sandbox does both. |
| Native macOS/Windows sandbox | Second mechanism (above); `sandbox-exec` is deprecated and cannot hide paths the way bind mounts do. |
| Shipping `try-local.sh` as the Mac product | No isolation between agents or from the user's files. |
| bwrap without a fresh `/proc` inside containers (bind the container's `/proc`) | The run would see every process of the container; runs of the same company share a uid and could read each other's `/proc/<pid>/environ`, which holds the run's secrets. |
| Proxmox LXC instead of a VM for phase 1 | Nested user namespaces in an unprivileged LXC (`nesting=1`) add a second unknown; the VM is what `ops/` already targets. LXC stays possible: `sandbox-check.sh` decides. |

## Per-OS matrix

| Where | Install path | Sandbox | Updates | Backups | Status |
|---|---|---|---|---|---|
| Linux server (Debian 13, systemd) | native: build or release binary, `ops/install.sh` | bwrap per run, `wb-<slug>` per company, nftables per user | `admin update <binary>` (snapshot, swap, restart, health check, automatic rollback) | six-hourly snapshots in the data dir, `admin snapshot`; host backup (PBS for the owner) | **phase 1** |
| Proxmox LXC (unprivileged, `nesting=1`) | native, as on a server | bwrap if nested user namespaces work | as server | as server; vzdump of the container | unverified: run `sandbox-check.sh` |
| Windows | native install inside WSL2 (Debian, `[boot] systemd=true` in `/etc/wsl.conf`) | as server, if the WSL kernel allows unprivileged user namespaces | as server | as server; the WSL disk (`ext4.vhdx`) belongs in the Windows backup | phase 2, unverified: run `sandbox-check.sh` |
| macOS, Windows, Linux with Docker | OCI image, `docker compose up -d` | bwrap inside the container, options per spike | pull a new image tag, recreate the container (see below) | snapshots inside the data volume; host backs up the volume | phase 2, blocked on the spike |
| macOS (development) | `scripts/try-local.sh` | **none** (`sandbox = "off"`, reported by `/health`) | rebuild and restart | none | exists; development only |

Fallback if the spike shows bwrap cannot run in a container without `--privileged`: macOS users
run a Debian VM (OrbStack machine, Lima, UTM) with the native install, exactly like a server, and
Windows users use WSL2. The image is then dropped, not weakened.

## Phase 1: what happens

No code change. On the dedicated VM, in this order:

1. Packages from `ops/README.md` "Install" plus a Rust toolchain and pnpm to build on the VM
   itself (a Mac binary does not run there).
2. `sudo sh ops/install.sh --binary … --web … --company test`, then
   `sudo sh ops/spikes/sandbox-check.sh wb-test` must print `RESULT: sandbox feasible`.
3. `ops/CUTOVER.md` from step 3 on. While Paperclip still runs elsewhere on the same
   subscription, the `global_tasks` limit there still applies.

Follow-up: `ops/CUTOVER.md` assumes HyperHQ is installed next to Paperclip on `vm-agents`; with a
dedicated VM, steps 1 and 4 (nftables copied from `pc-home`) change their wording, not their
content.

## Phase 2: the image

Nothing of this is built yet. What it has to be, and what changes in the code:

**Contents.** `debian:trixie-slim` with `bubblewrap`, `git`, Node 22 (NodeSource, as in `ops/README.md`), `ca-certificates`,
`sqlite3`; the `hyperhq` binary and the built web UI at the native paths
(`/usr/local/bin/hyperhq`, `/usr/local/share/hyperhq/web`). Images for `linux/amd64` and
`linux/arm64` (Apple silicon). Two volumes: `/var/lib/hyperhq` (all data, CLI versions included,
so `admin cli-install` works unchanged) and `/etc/hyperhq`. Port 8470 published to the host's
loopback only (`127.0.0.1:8470:8470`); inside the container the front listens on `0.0.0.0:8470`.
A generated config on first start, with `secure_cookies = false` for plain `http://localhost`.

**Run options.** Never `--privileged`. `cap_drop: [ALL]` plus only what the supervisor needs to
create users and drop to them (`CHOWN`, `SETUID`, `SETGID`, `DAC_OVERRIDE`, to be confirmed when
built), `no-new-privileges`, and the sandbox options the spike finds. Known from Docker's
defaults (checked 2026-11-08 against `moby/profiles` `seccomp/default.json` and moby's
`defaults.go`):

- The default seccomp profile allows `unshare`, `mount`, `umount2`, `setns` and namespace flags on
  `clone` only with `CAP_SYS_ADMIN`, returns `ENOSYS` for `clone3`, and does not allow
  `pivot_root` at all. bwrap needs all of these, so the image ships its own profile: Docker's
  default plus those syscalls unconditionally (`seccomp=<file>`; `seccomp=unconfined` is the
  test stand-in).
- Docker masks paths under `/proc` (`/proc/kcore`, `/proc/keys`, …) and mounts `/proc/sys`
  read-only. With those overmounts the kernel refuses a fresh `/proc` inside a new user
  namespace, the failure `docs/spikes/sandbox.md` notes. `systempaths=unconfined` removes them
  for the container. A run's fresh `/proc` belongs to its own user namespace, where the sandboxed
  process has no capabilities, so files like `/proc/kcore` stay unreadable for it; the spike
  checks that.
- On Linux hosts with AppArmor, `docker-default` denies `mount`; whether `apparmor=unconfined`
  is needed there (and not on Docker Desktop/OrbStack) is part of the spike.

**Supervisor (new code).** The container has no systemd, so a new subcommand
`hyperhq supervise` is PID 1's only child (`init: true`). It:

- recreates the company users at every start, because `/etc/passwd` resets with the container:
  for each `companies/<slug>/` the directory owner's uid is the user's uid; a new company gets
  the next free uid from 20000 up;
- starts the front as `hyperhq` and one worker per company as `wb-<slug>`, with the supplementary
  groups `install.sh` sets today (`setgroups` before `exec`), and restarts a crashed one with
  backoff;
- on SIGTERM forwards it and waits for the workers' drain; the compose file sets
  `stop_grace_period: 180s` like `TimeoutStopSec=180`;
- picks up a company added with `admin company-add` on the next container restart (enough for
  v1).

**Updates.** The binary in an image is immutable, so `admin update` and `admin rollback` refuse
inside the image (it sets `HYPERHQ_IMAGE=1`) and print the image commands instead:

| Native | Image |
|---|---|
| `admin update <binary>`: snapshot, swap, restart, wait for `/health`, roll back by itself | `docker compose pull && docker compose up -d`. At start `supervise` compares the binary's version with `data_dir/image-version`; on a change it takes `admin-snapshots/before-update-<UTC>/` first (last 5 kept, as today), then records the new version. No automatic rollback: Docker has none. |
| `admin rollback` | pin the previous tag in the compose file, `docker compose up -d` |
| `admin rollback --restore <dir>` | stop the container, `docker compose run --rm hyperhq admin restore <dir>` (new subcommand: the restore half of `rollback`, without systemd and without touching the binary), start with the previous tag |

**Egress filtering.** nftables per company user needs `NET_ADMIN` in the container. v1 ships
without it and says so in the image README; agents can reach any host the container can.

**Backups.** The snapshots work unchanged inside the volume. On macOS a named volume lives inside
the Docker VM's disk, which Time Machine does not see as files: the image README tells users to
copy `admin-snapshots/` out (or bind-mount only that folder). SQLite itself stays on the named
volume, not on a macOS bind mount.

**Release artifacts.** Per release-please version: Linux binaries (`x86_64`, `aarch64`) and the
web UI tarball on GitHub Releases for the native path; the image on `ghcr.io` with the same tag.
Built in CI.

**Code and ops changes, phase 2:**

- `hyperhq supervise` and `admin restore`; `admin update`/`rollback` refuse with `HYPERHQ_IMAGE`.
- `ops/docker/`: `Dockerfile`, `compose.yaml`, the seccomp profile, a README (install, first
  admin via `docker compose exec -u hyperhq hyperhq hyperhq admin …`, updates, backups, what is
  not filtered).
- CI: multi-arch image build and the release binaries.
- An image smoke test: the acceptance checklist of `ops/README.md` (sandbox part) inside the
  container.

## The open question and its spike

Does bwrap with HyperHQ's flags (`--unshare-all --share-net --die-with-parent`, fresh `/proc`,
the bind mounts of §6.4) run inside a container as an unprivileged user, and what is the
smallest set of `--security-opt`s for it?

```sh
sh ops/spikes/docker-sandbox-check.sh                   # seccomp=unconfined as the profile stand-in
SECCOMP=ops/docker/seccomp.json sh ops/spikes/docker-sandbox-check.sh   # once the profile exists
```

It builds a small test image, then runs the same checks as `sandbox-check.sh` (task folder
writable, `/var/lib` hidden, `.claude/` hidden and read-only, repo config and hooks read-only,
plus `/proc/kcore` unreadable)
under five option sets, from Docker's defaults up to seccomp + systempaths + AppArmor relaxed,
always with `--cap-drop ALL` and `no-new-privileges`. It prints the host's Docker and kernel
details, PASS or the first bwrap error per set, and the smallest passing set. Run it on each
target that matters: OrbStack and Docker Desktop on macOS, Docker Desktop on Windows, Docker on a
Debian host (AppArmor).

What the result means:

| Result | Plan |
|---|---|
| Passes with seccomp + `systempaths=unconfined` | as above; build the profile, re-run with `SECCOMP=` |
| Also needs `apparmor=unconfined` on Linux hosts | the compose file sets it; the image README says why |
| Passes on OrbStack, not on Docker Desktop | recommend OrbStack on macOS; Windows uses WSL2 native |
| Passes only with `--privileged`, or not at all | drop the image; macOS uses a Linux VM with the native install (fallback above) |
