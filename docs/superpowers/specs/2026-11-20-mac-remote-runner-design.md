# Remote runner on macOS – design

Date: 2026-11-20, revised 2026-11-22 and 2026-11-29 (after the spike, `docs/spikes/mac-runner-vm.md`; sudo for S5, agreed 2026-11-30) · Branch: `vakium/mac-runner-design-a25045` · TODO item 7
("Remote runner on macOS"). Builds on remote hosts (#98, `2026-11-19-remote-hosts-design.md`)
and the task-to-host binding (#105, `task_hosts`).

## Intent

The owner wants HyperHQ to work on their MacBook on its own: build software for several
platforms (Rust, TypeScript, iOS, macOS, …) and test it thoroughly – run it, click through it,
take screenshots. The owner works on the same Mac at the same time and must be able to say "let
me test it myself" and look at or take over the agent's screen.

So the agent gets its own Mac: a macOS VM (Tart, Apple's Virtualization.framework) on the
owner's Mac, with its own screen, auto-logged-in desktop and Xcode. Inside the VM a small program,
the **runner**, connects out to HyperHQ, takes runs for agents assigned to it and executes them
there: the `claude` CLI with native Read/Edit, builds, the Simulator, GUI apps. HyperHQ stays on
the Linux server and steers. A **Mac client** (a terminal command on the owner's Mac) sets all of
this up and opens the VM's screen on request.

#98 stays as it is: agents on the server that only now and then need a Mac command still use
`hosts:` over SSH.

## Goals

- `hyperhq mac setup` on the owner's Mac: installs Tart, lets the owner pick an image, creates
  and configures the VM, installs the runner inside it and pairs it with HyperHQ. One command,
  plus one pairing code pasted from the HyperHQ UI, plus one guided privacy step (below).
- An agent with `run_on: <label>` in its AGENT.md runs on a runner with that label: CLI, tools,
  Read/Edit, builds, iOS Simulator, macOS apps with screenshots and clicks, all inside the VM.
- The runner dials out (HTTPS to the HyperHQ front). No inbound port on the Mac or the VM.
- Same behaviour as a local run for everything people see: live run log, silence and max-run
  timeouts, stop button, chats, approvals and questions over HyperHQ's MCP tools, results in the
  task's `results/`, usage and rate limits.
- "Let me test it": the owner opens the VM's screen with `hyperhq mac open`, or with a button in
  the HyperHQ web UI (`vnc://` link) when the browser runs on that Mac, and works in it alongside
  or instead of the agent.
- Each run inside its own Seatbelt sandbox (`sandbox-exec`) inside the VM: it writes only its own
  folders and Xcode's per-user caches and cannot read other runs' folders, tokens or secrets.
- A runner that goes quiet (lid closed, Wi-Fi lost, VM stopped) → its run is stopped and requeued
  without counting an attempt; the task waits for that runner with a reason, as for #98 hosts.
- The runner is one OS-neutral program (`hyperhq runner`, the same binary as the server). This
  change ships it for macOS; a Linux runner (with the existing bwrap sandbox) and Windows later
  reuse the protocol.

## Non-goals (this change)

- A runner on Linux or Windows machines (protocol ready, not shipped).
- A fresh VM per run. The VM is persistent; `hyperhq mac reset` recreates it from the image.
- More than two macOS VMs per Mac: Virtualization.framework and the macOS licence allow two.
- `stdio` connectors on the runner: their programs live on the server. `http` connectors work.
- Filtering internet traffic from the VM. Private networks and the tailnet are blocked (below);
  the internet is open to runs, documented.
- Folder projects (`project.folder`): the folder lives on the server and is shared by all tasks
  of the project. A `run_on` agent's run for such a task fails setup with an inbox item.
  Repository projects and tasks without a project work.
- Resuming CLI sessions on the runner: runs on a runner start fresh (the transcript stays on the
  Mac and goes with the run). Local sandboxed runs keep it since 2026-12-06 (spec §6.4).
- Code signing for devices and TestFlight (keychain with certificates in the VM). Untested.
- Apple Shortcuts for start/open. `hyperhq mac open` covers it; a Shortcut that runs it is a
  later nicety (whether `shortcuts sign` works without an Apple ID is untested).
- Our own VM image built from an IPSW. Fallback if Cirrus' images stop fitting (TODO item).

## Anti-goals

- A run that can read another run's token, secrets or Claude credential.
- Run files (secrets, token, credential) that stay in the VM after the run.
- A run that can change what later runs execute: the runner binary, its launcher, the CLI, shell
  profiles, LaunchAgents (see the known limit under "Inside the VM").
- A silent fallback to "no sandbox" in the VM.
- A runner token that can do more than run this runner's jobs.
- The VM reaching the owner's files: no shared folders from the Mac into the running VM.

With "agents may sudo" on, the first three hold only against runs without root: a run with root
can do anything inside the VM. The VM stays the boundary to the owner's Mac.

## Calls made without the owner (check these)

- **The default image is Cirrus' `macos-golden-gate-xcode` (macOS 27, Xcode 27.2, iOS/tvOS/
  watchOS/visionOS 27.x Simulator runtimes): 77 GB download, 94 GB disk.** Only this image
  avoids copying Xcode and runtimes in. `base` (32 GB download, Homebrew, Node, Rosetta, guest
  agent, no Xcode) is offered for non-Apple work; `vanilla` is not offered: it has no guest agent,
  so its disk cannot grow and the iOS runtime does not fit (tested, see Evidence). Tags are pinned
  (`:27.2`, not `:latest`); `hyperhq mac upgrade` moves to a new tag.
- **Tart is installed by the client** from its pinned GitHub release (signed and notarized app,
  sha256 checked), not through Homebrew, whose `openai/tools` tap needs `brew trust`. Tart's
  licence (FSL-1.1-ALv2, "Competing Use" clause, Apache 2.0 after two years) – the owner checks
  whether HyperHQ as a product counts as competing use before release.
- **Runs execute as the image's own user `admin`, without passwordless sudo** (owner's pick
  2026-11-22: no extra user). Cirrus already set it up with auto-login, Screen Sharing and the
  Setup Assistant done. The client removes `/etc/sudoers.d/admin-nopasswd`, gives `admin` a random
  password and keeps it in two places, never in the VM: the owner's login keychain on the Mac
  (`security add-generic-password`), which the client uses for maintenance (`sudo -S` over SSH,
  key login only), and HyperHQ's vault as worker-only secret `RUNNER_PASSWORD_<LABEL>` (like #98's
  `HOST_KEY_*`: no run ever receives it), which the runners page shows to admins ("Show
  password") for Screen Sharing from the browser. The client sends it along with the pairing
  code; the runner token cannot read it, because a process escaped from a run could read that
  token. Screen Sharing logs in as `admin` with it. Without this, anything that runs outside
  the sandbox could become root. (Seatbelt kept runs from starting
  setuid programs on the owner's Mac, see Evidence; not checked in the VM.)
- **sudo for agents goes through an approval by default.** Agents sometimes need root (install a
  built `.pkg`, a LaunchDaemon or system extension of the app under test, `xcode-select`,
  `/etc/hosts`, certificates). The agent calls the MCP tool `request_sudo(command, reason)`. A
  person sees the exact command as an approval in HyperHQ. After a yes, a small root helper in the
  VM runs it, and the output goes back to the agent. A yes covers one run of that command, not the
  contents of the files it uses, which a run can still change. **Owner's decisions
  (2026-11-30):** only people who are company admins may say yes; the call waits up to 4 minutes
  for them, then the run ends and a later yes wakes the agent; a command still running when its
  run is stopped or has ended is stopped.
- **"Agents may sudo"** is a runner setting (runners page or `hyperhq mac sudo on|off`). While it is
  on, `max_runs` counts as 1, because parallel runs with root collide (`xcode-select`, `simctl
  erase all`, a `.pkg` over the app the other run tests) and one prompt-injected run could read the
  other's secrets. There is no way around that limit. The way back from any damage is
  `hyperhq mac reset`. **While it is on, `request_sudo` runs
  without asking a person** (owner, 2026-11-30). Commands still go through the helper, with its
  log, time limit and stop, and nothing changes in `/etc`. Scripts that call `sudo` themselves do
  not work; the agent asks for the whole script instead. The first idea, a `NOPASSWD` rule that
  the helper writes and removes, would only help what has left the sandbox: on the owner's Mac,
  Seatbelt does not start setuid programs such as `sudo` (see Evidence; not checked in the VM,
  where SIP is off).
- **All runs of a task bound to a runner go to that runner**, including agents without `run_on`
  (reviewers, mentioned agents, leads) (owner left it to this recommendation, 2026-11-22). There
  is one working copy, in the VM, and a reviewer can try the app in the Simulator itself. A task is bound by its first runner run and stays bound until it is closed or the runner is
  revoked or reset (then: inbox item, task unbound, next run starts from origin).
- **`admin` can write `/Applications` and Homebrew (`/opt/homebrew`).** A sandboxed run cannot;
  an app it starts through LaunchServices could (see "Inside the VM"). Accepted: one VM belongs to
  one company, and `hyperhq mac reset` restores the image.
- **Secrets leave the server.** During a run the Claude credential, the run token and the
  agent's secret files sit in the run folder in the VM (0600 in a 0700 home) and are deleted when
  the run ends and at every runner start.
- **The VM owns the task's working copy.** A task run on a runner is bound to it (#105's
  `task_hosts`). Its folder (`repo/`, `results/`) lives in the VM; the runner clones the
  repository there from origin. After every run the runner uploads `results/` and the agent's
  memory to the server; the server's `repo/` for that task is not used. The code reaches people
  through the pushed branch, as today. A task first worked on the server and later on a runner
  starts from origin, not from the server's uncommitted state.
- **Cloning in the VM** uses the run's `GITHUB_TOKEN` secret for `https://github.com/…` URLs;
  other URLs need access the runner user already has (documented). The worker's git settings for
  task clones are applied the same way.
- **Xcode's own sandboxes are off for `admin`.** Any outer Seatbelt makes inner `sandbox-exec`
  calls fail (tested). Setup turns off SwiftPM's manifest and plugin sandboxes and Xcode's
  user-script sandboxing for `admin`; the briefing tells the agent to use `swift build|test
  --disable-sandbox`.
- **`~/Library/Developer` and `~/Library/Caches` are shared by all runs in the VM**
  (DerivedData, Simulator devices, SwiftPM caches): builds stay fast and the Simulator works. A
  run could tamper with another run's DerivedData. Accepted: one VM belongs to one company.
- **Mach services are open** (`(allow default)` base): the Simulator, LaunchServices and GUI
  scripting need them. Seatbelt here guards files, not IPC. Of the signals, only SIGKILL leaves the
  sandbox: `xcodebuild test` has to end `xctest`, which runs outside the run's sandbox, and hangs
  when the profile denies that. (The owner approved dropping the signal rules altogether on
  2026-11-29; the review found that a run could then freeze the runner with SIGSTOP, which would
  keep its lock and stop no run any more. The narrower rule was enough for the spike's iOS test;
  other Xcode flows are untried. Its cost: a run can end apps it opened only with `kill -9`.) So a run can still kill the runner or the launcher (an
  app it starts through LaunchServices should be able to as well; not tested). That must not leave
  a CLI running unwatched: the runner notes each run's process group in `pids/`, ends leftover
  groups at its next start and holds a lock, so two runners never run at once. Runs can neither
  read nor write `pids/` and the lock: whoever can open the lock file can take the lock. Once S4b-2
  is built, the launcher restarts the runner and launchd restarts the launcher.
- **Nothing outside the sandbox goes through `xcrun` or a PATH that runs can write.** `/usr/bin/git`
  and other shims use `xcrun`, which keeps a lookup cache (`xcrun_db`) in the user's temp folder.
  Runs can write there. Whether a changed cache redirects a shim was not tried. The runner calls
  Xcode's own `git` by path (with S4b-2 also CoreSimulator's own `simctl`) and keeps its short
  launchd PATH. `claude` in `runner.toml` has to be an absolute path. Runs get a PATH of their own
  (`path` in `runner.toml`); in the default, the folders runs can write come last.
- **The runner clones out of reach of runs.** It builds the clone in `clones/<run>`, which runs can
  neither read nor write, and moves it into the task folder in one step. Otherwise a process still
  running there could plant a hook that git runs outside the sandbox, with the GitHub token.
- **One run at a time per runner by default** (`max_runs = 1`), more by setting (not with
  "agents may sudo", see above).
- **The VM reaches HyperHQ through the Mac's Tailscale** (tested: the front's `/health` answers
  from inside the VM, MagicDNS resolves). That path also reaches the rest of the owner's tailnet
  and LAN. Tart's Softnet filter fixes that: by default it lets the VM reach only globally
  routable addresses, so the client allows just the front's address and Tailscale DNS
  (`--net-softnet-allow <front ip>/32,100.100.100.100/32`); the internet stays open. **Softnet
  needs root on the Mac** (tested: "root privileges are required to run and passwordless sudo was
  not available"). Homebrew's `softnet` belongs to the owner, so a `NOPASSWD` rule for it would let
  any of the owner's processes become root. The client therefore installs `softnet` root-owned
  (pinned release, sha256) under `/usr/local/libexec/hyperhq/` and adds one sudoers rule for
  exactly that path – a change to the owner's Mac, asked for with an explanation; the owner can
  decline. **Without Softnet the VM reaches the owner's whole tailnet and LAN**; `status` and the
  runners page say so. Spike: Softnet together with the Mac's Tailscale.
- **Protocol version with a window.** The runner reports its protocol version; the server accepts
  its own and the previous one, so a server release does not stop Mac runs. Only a missing pinned
  CLI version makes the runner "not ready" until `hyperhq mac upgrade`. Self-update of the runner
  is a later change.
- **Toolchains and caches in the home are shared and writable for runs; Homebrew is read-only**
  (owner, 2026-11-29). The images bring Homebrew, Node 24, pnpm, yarn, mise, rbenv, gh, cmake
  (base) and Xcode tools, SwiftLint, xcodes (xcode); no Rust. Runs may install and cache
  toolchains: the profile allows writes to `~/.cargo`, `~/.rustup`, `~/.npm`, `~/Library/pnpm`,
  `~/.cache`, `~/.local/share/mise` (list the builder's to extend). `HOME` is per run, so the job
  points `CARGO_HOME`, `RUSTUP_HOME`, `npm_config_cache` and `PNPM_HOME` at the real home. Cargo's
  login files (`credentials`, `credentials.toml`) stay closed, and `~/.cargo` cannot be moved to
  get at them. Open question for the owner: private code (Cargo git checkouts, the npm cache) may
  stay in these caches for later runs to read. Builds stay fast and an agent
  can `rustup` what it needs. Trade: a run can change the tools later runs use – accepted like the
  shared DerivedData; `reset` restores the image. Runs use `/opt/homebrew` but cannot write it:
  login shells commonly load it (`brew shellenv`), so a changed `brew` would run in them, against
  the anti-goal above. `brew install` needs an approved command (`request_sudo`, run as `admin`,
  see "Root helper"). A separate Homebrew per task is not planned. Runner binary, launcher, CLI, shell profiles and LaunchAgents stay
  protected.
- **Privacy grants are given to a small launcher app, not to the runner binary.** Screen
  Recording and Accessibility (needed for screenshots and clicks) are tied to the code signature
  of the process macOS holds responsible. An ad-hoc signed `hyperhq` changes signature on every
  update and would lose them. `HyperHQ Runner.app` is a tiny launcher that changes rarely, starts
  the runner as its child and is what the owner grants once. Spike result: the grants reach the
  sandboxed run and survive a new child. They belong to exactly this build of the launcher: a
  changed launcher has none, and the original gets its own back. So the launcher has its own version,
  and an update replaces it only when that version changes; the owner then grants both again. It
  passes SIGTERM on and ends the runner before it exits. Fallback: Developer ID signing (needs an
  Apple Developer account – owner call).
- Profiles are rendered on the server (testable on Linux CI), the runner only applies them.
- `sandbox-exec` missing or failing its self-check → the runner reports "not ready", runs wait.

## Approaches considered

Where the agent works (research and tests: side-session notes `mac-runner-sandbox-research.md`):

1. **macOS VM per Mac via Tart (chosen, owner's pick 2026-11-21).** Own screen and desktop, so
   GUI tests do not disturb the owner, and the owner can look in. ~1–2 % slower than the host at
   equal cores (measured). Costs: big image, at most two VMs per Mac, licence question, one-time
   privacy grants inside the VM.
2. **Second macOS user on the owner's Mac + Seatbelt per run** (first draft of this spec). No
   image, full speed, Simulator worked over SSH without a GUI session. Rejected: macOS GUI apps
   need a logged-in GUI session, which a hidden second user does not have; the owner cannot watch
   or take over; one mistake in the setup touches the owner's real system.
3. **Apple `container`**: Linux containers only, no Xcode. Not applicable.
4. **Per-run fresh VM clone** (Orchard/CI style): strongest isolation, ~30 s start, but loses
   build caches and the owner's "look at what the agent left open". Possible later.

Which image:

1. **Cirrus images (chosen).** Cirrus' macOS 27 template creates `admin` with Tart's
   `--provisioning-opts` (Virtualization.framework's first-boot provisioning: user, password,
   auto-login, SSH), then disables Gatekeeper and enables Screen Sharing by typing into System
   Settings over VNC (Screen Sharing needs a UI grant), and sets sudo, sleep, screen lock and
   `safaridriver` by shell. `base` and `xcode` add the guest agent (clipboard, disk growth),
   Homebrew, Rosetta, Xcode and runtimes. Cirrus maintains that keystroke automation per release.
2. **Our own image from an IPSW** (`tart create --from-ipsw` with `--provisioning-opts`): smaller
   download from Apple's CDN, our user from the start. We would have to maintain the Gatekeeper and
   Screen Sharing automation ourselves, which breaks when Apple changes System Settings. Fallback.

App Sandbox was ruled out: `xcrun` refuses to run inside it and children inherit it.

Connection (research: GitHub Actions, Buildkite, Orchard/Tart, Coder, Claude Code's self-hosted
runner, VS Code Remote-SSH):

1. **The runner dials out (chosen, owner's pick 2026-11-21).** Every runner product does this;
   only IDEs go in over SSH. No inbound port, works behind NAT and on a laptop that changes
   networks, heartbeat built into the protocol.
2. **The server SSHes in.** Reuses #98's SSH config, but needs `ssh -R` for the MCP socket –
   forbidden on the owner's hardened Mac (`AllowStreamLocalForwarding no`, which a later config
   file cannot turn back on) – and a silent process survives a vanished client while sshd's
   `ClientAliveInterval` is off (tested). Rejected.

## Design

### Mac client (`hyperhq mac …`, on the owner's Mac)

The macOS build of `hyperhq` (release asset `hyperhq-<version>-aarch64-apple-darwin.tar.gz`,
downloaded with `curl`, so no quarantine flag). Subcommands:

- `setup` – interactive, every step printed before it runs, idempotent (re-running continues):
  1. Check: Apple silicon, free disk ≥ image size + 20 GB. The image follows the Mac's macOS:
     a macOS 27 Mac gets `macos-golden-gate-*`, a macOS 26 Mac `macos-tahoe-*` (a guest newer
     than the host is not assumed to work; to verify).
  2. Install Tart (pinned GitHub release `tart.tar.gz`, checked against its `checksums.txt`) into
     `~/Applications/Tart.app` + `~/.local/bin/tart`; Softnet as above, if the owner agrees.
  3. Shorter DHCP leases for the VM network (Tart's advice when VMs come and go; asks for the
     owner's password via `sudo`):
     `sudo defaults write /Library/Preferences/SystemConfiguration/com.apple.InternetSharing.default.plist bootpd -dict DHCPLeaseTimeSecs -int 600`
  4. Image choice: `xcode` (default) or `base`, with sizes. CPU and memory: default half the
     cores and half the RAM (at least 4 / 8 GB), disk 140 GB.
  5. `tart pull <image>:<tag> --concurrency 4` with progress; an interrupted pull resumes on the
     next `setup`. (ghcr delivered ~3–4 MB/s here; more connections did not help.)
  6. `tart clone`, `tart set <vm> --cpu … --memory … --disk-size 140 --display 1280x800
     --display-refit` (window follows resizing; 1920x1200 was too big on a laptop). The image's
     guest daemon grows APFS to the new size at boot (Cirrus' Xcode template relies on it).
  7. Start the VM headless (`tart run --no-graphics --suspendable` with the Softnet filter, as a
     LaunchAgent of the owner so it comes back after login), wait for SSH, install the client's
     key for `admin` (the image's default password is used this once, by the client), then over
     SSH: remove the `NOPASSWD` rule, randomise `admin`'s password (keychain), re-arm auto-login
     with it (`sysadminctl -autologin set`, because `/etc/kcpassword` holds the old one), change
     the login keychain's password to match, reboot and check the GUI session, switch off password
     login for SSH, Xcode first launch and licence, Xcode sandbox defaults for `admin`, keyboard
     layout and time zone from the Mac's settings, install `HyperHQ Runner.app`, the runner
     binary and the root helper (root-owned), the runner's LaunchAgent for `admin`.
  8. Pairing: the owner creates a runner in the HyperHQ UI (label, max runs), copies the one-time
     pairing code and pastes it; the client exchanges it (with the VM password, for the vault)
     for the runner token and installs that in the VM. `reset` ends with a new pairing code,
     which also replaces the stored password.
  9. Privacy step (below). Then a self-test: the runner takes a screenshot (must not be blank)
     and reads its own window through Accessibility, and reports "ready" to HyperHQ.
- `open` – sets the marker that keeps the cleanup after a run from closing the owner's windows
  (see "Known limit"), then opens the VM's screen in macOS Screen Sharing (`open vnc://admin@<vm ip>`; the guest's
  own Screen Sharing, enabled in Cirrus images). The first time, the client hands the password
  to Screen Sharing so it can remember it in the keychain; `hyperhq mac password` prints it, and
  the runners page shows it to admins for the browser's "Open screen" link. `--window` restarts the VM with Tart's window instead
  (`--display-refit` only matters there).
- `start`, `stop` (shuts the VM down from inside; after a `tart stop`, the last writes were missing),
  `pause` (`tart suspend`; spike: with a run going), `status` (VM state, IP,
  runner state, current run).
- `reset` – recreate the VM from the pulled image, then steps 7–9. First it asks the runner to
  upload pending results and memory, lists task folders with unpushed commits or uncommitted
  changes, and asks before deleting. Bound tasks are unbound (inbox item, next run from origin).
- `upgrade` – new runner version and pinned CLI versions into the VM; with `--image <tag>` a new
  image (implies reset).
- `remove` – as `reset` without recreating: delete the VM, its LaunchAgent and keychain items;
  `--all` also the pulled image and Tart.
- `sudo on|off` – the "agents may sudo" setting (also on the runners page).

**The privacy step must be easy** (owner, after the test: the manual way was too fiddly). The
client shows the VM's screen, opens the exact pane inside the VM
(`x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture`, then
`?Privacy_Accessibility`), reveals `HyperHQ Runner.app` in a Finder window next to it, and says in
one line per step "drag it into the list, switch it on". It polls until the grant is seen, then
goes on. It asks `launcher --status` through `open`; from a shell, that shows the shell's grants.
After the launcher changed, the old entry still looks switched on but does not count (seen on the
VM): the client has the owner remove it (−) and add the app again. macOS may also show "… requesting to bypass the system private window picker" once
(tested); the client tells the owner to click Allow. Whether macOS asks this again periodically,
and whether a PPPC profile could pre-grant any of it without MDM, is unverified – spike.

Xcode on the host is not copied into the VM in this change (the default image has it). If a later
change does: stream it (`tar | ssh 'sudo tar -x'`); a `--dir` share breaks Xcode's symlinks
(tested).

**As built (S6, 2026-12-02)** – where it differs from the list above:

- Owner's decisions: SIP is not required, `setup` says when it is off; macOS' automatic updates in
  the VM are switched off (a new macOS comes with `upgrade --image`); there is no `mac sudo` (the
  client has no admin credential; the switch comes with the runners page); Tart is the client's own
  pinned copy.
- The client's key goes into the VM through `tart exec` (guest agent), so the image's default
  password is not used. After that, SSH reads keys from a root-owned file, runs no `~/.ssh/rc`, and
  sets `ZDOTDIR=/var/empty`, so zsh reads no startup file of `admin`: both would run before the
  client's commands, which carry `admin`'s password. (A locked `~/.zshenv` is not enough: zsh
  prefers a compiled `.zshenv.zwc` beside it.)
- The VM runs with `--no-clipboard`: a run could read what the owner copies on the Mac. This closes
  Tart's clipboard channel (the guest agent's) and overrides the reason "Vanilla has no shared
  clipboard" below: the owner cannot paste through it. Whether Screen Sharing shares a clipboard of
  its own while `open` is in use is not verified.
- Text from the VM loses its control characters before it reaches the owner's terminal.
- `runner.log` is truncated by the runner above 10 MB. `newsyslog` renames the file, which launchd
  keeps writing to.
- The CLI is the npm package's native binary, checked against the registry's checksum and unpacked
  by root. No `npm` runs as root (Homebrew's files belong to `admin`).
- The privacy step takes no test screenshot, and `setup` runs no self-test that reports "ready":
  neither can be done from outside the launcher yet.
- `reset` pulls the image before it asks, so the list is what is there when the VM is deleted. A run
  that starts while the question is open is not on it.
- The list covers repositories in task folders and names other files in task and chat folders; it
  does not look into submodules, and says so. Files git ignores are not listed.
- A fresh VM files one inbox item per unfinished task that was bound to the runner.
- Not changed after review: the Xcode images are pinned by tag, not digest (no digest was verified
  against a downloaded image); the CLI's checksum comes from the same npm registry as the download
  (it catches a broken download, not a registry that lies); `dscl` gets the new password as an
  argument inside the VM, which happens while the VM has passwordless sudo and no runner yet.
- `reset` cannot make the runner upload; it lists unpushed and uncommitted work, says when a run is
  active and that results which did not reach HyperHQ are lost, and deletes only after a typed `yes`
  (a VM this client did not create: the VM's name). Git looks at the repositories under a Seatbelt
  profile that lets it start nothing, write nothing and reach no network. The image is downloaded
  before the VM is deleted.
- `open` prints how to get the password instead of handing it to Screen Sharing.

### Inside the VM

```
/Library/HyperHQ/HyperHQ Runner.app   launcher, holds the privacy grants (root-owned; not in
                                      /Applications, which admin can write)
/usr/local/hyperhq/bin/hyperhq        runner binary (root-owned)
/usr/local/hyperhq/bin/hyperhq-procs  lists processes for the cleanup (root-owned)
/usr/local/hyperhq/bin/hyperhq-ui     what `hyperhq ui` runs to click and type (root-owned)
/usr/local/hyperhq/in-use             the owner's marker (root-owned)
/usr/local/hyperhq/cli/<version>/     pinned claude CLI versions (root-owned)
/usr/local/hyperhq/root/              root.toml and the root token (root-owned, 0700/0600)
/Library/LaunchDaemons/dev.hyperhq.root-helper.plist
                                      root helper for approved sudo commands (root-owned)
~admin/hyperhq/runner.toml            server URL, label (0600)
~admin/hyperhq/token                  runner token (0600)
~admin/hyperhq/tasks/<task>/          task folder: repo/ (clone from origin), results/
~admin/hyperhq/chats/<chat>/          a chat's working folder
~admin/hyperhq/memory/<agent>/        the agent's memory (downloaded per run, uploaded after)
~admin/hyperhq/runner.lock            held by the one running runner
~admin/hyperhq/runner.log             the launcher's and the runner's log
~admin/hyperhq/baselines/<run>        what ran before the run, until the cleanup
~admin/hyperhq/pids/<run>             the CLI's process group while it runs
~admin/hyperhq/clones/<run>/          a clone being made, moved to tasks/<task>/repo
~admin/hyperhq/runs/<run>/            private dir: prompt.md, settings.json, mcp.json, token,
                                      env, argv, secrets/, skills/, claude-config/, home/, tmp/,
                                      profile.sb
```

Binaries, launcher and root helper are owned by root and installed by the client with `admin`'s
password, so a run (no sudo) cannot replace what later runs execute. For the same reason the runner
does not install CLI versions itself: it reports a missing pinned version, the server shows "runner
not ready: CLI <v> missing", and `hyperhq mac upgrade` installs it.

`HyperHQ Runner.app` runs as a LaunchAgent in `admin`'s GUI session (auto-login), so the
Simulator, LaunchServices (`open`), `screencapture` and the Accessibility API work. It starts
`hyperhq runner` as a child, with a fixed environment, restarts it on exit and stops it when it is
stopped itself. The hardened runtime and a `__RESTRICT` section keep libraries named in
`DYLD_INSERT_LIBRARIES` out of the app that has the grants; with SIP off, as in the image, only the
section does. If the launcher goes away, the runner stops.

**Clicking and typing.** System Events (`osascript`) refuses every sandboxed caller we tried
(error -10004, even under `(allow default)`). The Accessibility API works there, and `hyperhq ui`
uses it to read, click and type (slice S5b, `2026-12-02-mac-runner-ui-design.md`).

**The guest agent runs as root from Homebrew.** The image's `tart-guest-daemon` LaunchDaemon runs
`/opt/homebrew/bin/tart-guest-agent` as root, but `admin` owns that file. A process of `admin`
outside the sandbox could replace it and become root (from reading the files, not tried). Setup
(S6) makes a root-owned copy outside Homebrew, points the daemon at it, and checks the image for
more files like this one. Until then the VM gets only test tasks without real secrets.

**Root helper.** A LaunchDaemon (`hyperhq runner --root`) with its own token (root-only file,
valid only on `runner/root/*`). It does not listen locally: it fetches approved commands from the
server itself, so nothing in the VM can hand it a command. The server URL, the user and the token
come from its own root-only folder. The user's home comes from the user database, because
`admin` can write `runner.toml` and whoever has the runner token can fake the home it reports. It
takes only `https://`.

It runs one command at a time with `/bin/sh -c`, a fixed environment, the system `PATH` and a limit
of 10 minutes, as root in the run's working directory. Runs can write that folder. So the helper
opens every folder below the resolved home without following links and starts the command in the folder it
opened. A folder swapped after that has no effect. A command starts only while its run is
still running and has called `request_sudo`, and the server hands it out at most once. Right before
the start, the helper asks the server once more, because its answer can be old (the VM slept). If the
helper restarts or an answer is lost, the command is not run again, and the agent is told that it
may have run. A poll that arrives late, or still waits after a newer one of the helper, counts for
nothing. A person's no answers the same call for a day, without asking again, until a person
comments on the task.

Exception: Homebrew refuses `brew install` as root. If the first word is `brew`, the whole line
runs as `admin` (with the group `admin`), outside the run's sandbox. A run can kill such a command
(SIGKILL leaves the sandbox), but not root's commands or the helper.

**When its run is stopped or has ended, the command is stopped** (if the CLI exits by
itself, only after the exit report): SIGTERM to its group, SIGKILL after 10 s.
The cleanup after a run never ends a command that still runs below the helper. It fails instead, so
the runner takes no new work until the helper has stopped the command. It looks again after the
server has taken the exit report, because a command can be handed out until then. A second look
waits for a cleanup that is going on, and the server gives the runner no new run while its helper
still runs the command of a run that is over. After that, what `brew` left
running as `admin` is ended like everything else the run left. Processes of root that left the
command's group stay, and so do all changed files. A command that runs as root can also set the
owner's marker, change the runner or read its token: that is part of saying yes to it.

**Known limit:** a process a run starts through LaunchServices (`open App.app`) or `launchctl
submit` is started by launchd, outside the run's Seatbelt profile, as `admin`. Opening the built
app is exactly what GUI tests need, so this stays open. Such a process can read what `admin` can
read (other runs' folders while they exist, the runner token) and write `/Applications` and
Homebrew. Mitigations: `max_runs = 1` by default; the run dir is deleted after the run; after the
run the runner ends every `admin` process started during the run's time window that it did not
start itself, except macOS' own services and the client's sessions (owner, 2026-11-29: macOS
starts `admin` processes of its own all the time). First it shuts down the simulators booted
during the run (`simctl shutdown`). It does this while no run is active, and new runs wait for it.
Processes and their real paths come from the kernel (`hyperhq-procs`), not from names a program can
choose. A run can kill the runner and any tool. So the list from before each run is on disk, and
while a cleanup has not finished, the runner takes no new work and says why. If the owner used the VM during the run, it ends nothing and
lists those processes in the runner's log, so it never closes the owner's windows. It knows this
from a marker (owner, 2026-11-29): `/usr/local/hyperhq/in-use`, which `hyperhq mac open` sets and
which counts for 8 hours. Input or a Screen Sharing connection may be faked by a run. The marker
has to belong to root: the processes to end run as `admin` outside the sandbox and could create
one that `admin` can write. A command that runs as root can create it anyway. The cleanup is
off unless `runner.toml` says `cleanup = true`, which only setup writes, so a runner started on a
developer's Mac never ends their programs. The
runner token only lets its holder take this runner's jobs, and the owner can revoke it. The VM is
the boundary to the owner's Mac.

### The runner protocol (over the front, HTTPS)

New routes under the company API, behind the front's existing proxy, authenticated with the
runner token (`ghq_rk_<slug>_…`, a new key kind next to service keys, scoped to runner routes
only, revocable on the runners page):

- `POST runner/pair` – called by the Mac client: pairing code and VM password → runner token and
  root token (code: one-time, 15 min; the password goes to the vault).
- `POST runner/root/poll` and `POST runner/root/commands/{id}/result` – for the root helper, with
  its root token (`ghq_rr_<slug>_…`): the next approved command, whether to stop the current one,
  and the result. The runner token does not work there, nor the root token elsewhere.
- `POST runner/poll` – long-poll (≤ 30 s). Body: version, OS, CLI versions, sandbox self-check,
  VM IP, free disk, current runs. Answer: nothing, a new job, or control messages for current
  runs (stop with signal, chat input). Every poll is the heartbeat.
- `GET runner/jobs/{run}/bundle` – the job as a tar: private dir, memory, argv, env, profile,
  repo URL and branch, task files other than `repo/`.
- `POST runner/runs/{run}/events` – stream-json lines in batches (≤ 1 s, small bodies).
- `POST runner/runs/{run}/exit` – exit code or signal.
- `PUT runner/runs/{run}/results` – `results/` and memory as tar, in parts below the front's
  16 MiB body limit.

The CLI reaches HyperHQ's MCP tools through `hyperhq mcp-stdio --url <front>/api/company/mcp
--token-file <run dir>/token`: the same bridge as today, over HTTPS instead of the worker socket.
The front opens `mcp/tools`, `mcp/call` and `mcp/ack` (a result arrived) to the outside for run tokens only (the worker checks
them as today); `internal` and `health` stay blocked.

**Lost connection.** Server: no poll for 60 s while the runner has a run → `StopReason::HostLost`,
requeued without an attempt; the task stays bound to the runner ("waiting for runner <label> to
return the task's files"). Runner: no successful poll for 120 s → stops its runs (SIGTERM to the
group, 10 s, SIGKILL), keeps their task folders, and on reconnect first uploads their results and
memory, then asks for work. A run ended by the server meanwhile is not resumed (as everyone else
does: lost → requeue). A laptop asleep pauses the VM too; on wake both sides see the gap and act
as above. A session that ends without an exit report and without host loss counts as `Crashed`
(an attempt counted, so a broken runner cannot loop).

### The Seatbelt profile

`run/sandbox.rs` gets `seatbelt_profile(plan: &SandboxPlan, mac: &MacPaths) -> String` next to
`bwrap_args`, from the same `SandboxPlan` with VM paths. Shape (last matching rule wins):

```
(version 1)
(allow default)
(deny file-write*)
(allow file-write* <task dir> <memory dir> <run dir> <rw paths>
                   ~/Library/Developer ~/Library/Caches <toolchain dirs, see Calls>
                   /private$(getconf DARWIN_USER_TEMP_DIR) /private$(getconf DARWIN_USER_CACHE_DIR)
                   /dev/null /dev/tty /dev/dtracehelper /dev/ptmx #"^/dev/ttys[0-9]+$")
(deny file-read* file-write* ~/hyperhq/runs ~/hyperhq/tasks ~/hyperhq/chats ~/hyperhq/memory
                             ~/hyperhq/{token,runner.toml,runner.lock,runner.log}
                             ~/hyperhq/{pids,clones,baselines}
                             ~/.ssh ~/.config/gh ~/.git-credentials ~/.netrc
                             ~/.cargo/credentials ~/.cargo/credentials.toml)
(allow file-read-metadata ~/hyperhq/runs ~/hyperhq/tasks ~/hyperhq/chats ~/hyperhq/memory)
                             ; these four folders only (literal): without it cd and realpath
                             ; fail in the run's own folder
(allow file-read* file-write* <run dir> <task or chat dir> <memory dir> <rw paths>)
(deny file-write* <masks: task dir/.claude, workdir/.claude>)
(deny file-write-unlink ~/.cargo)      ; only the folder itself (literal): it cannot be moved
(deny signal)
(allow signal (target same-sandbox))
(allow signal (signal-number SIGKILL)) ; xcodebuild ends xctest, which runs outside
```

The runner starts `sandbox-exec -f <run dir>/profile.sb -D TMP=… -D CACHE=… <claude> <argv>` in a
new process group, environment cleared to the run's `env` plus `TMPDIR` and `CLAUDE_CODE_TMPDIR`
in `<run dir>/tmp` (the CLI ignores `TMPDIR`), `XCODE_XCCONFIG_FILE` with
`ENABLE_USER_SCRIPT_SANDBOXING = NO`. A macOS CI test checks the profile with the real
`sandbox-exec`: own dirs writable and reachable (`cd`, `realpath`), other runs and the token
refused, of the signals only SIGKILL reaches processes outside.

### Worker side

- **Runner records** (new table: label, max runs, "agents may sudo", last poll, reported state,
  protocol version, VM IP), a runners page next to hosts with "Add runner" (pairing code), pause,
  revoke, the sudo setting, and an "Open screen" link (`vnc://admin@<VM IP>`, shown with the note
  "works in a browser on that Mac": the VM's address is only reachable from the Mac it runs on).
- **Agent config**: `Front` (`worker/agents.rs`) gets `run_on: Option<String>` (one label),
  validated like `hosts` and guarded by `grants_beyond`.
- **Scheduler**: `tick` picks a runner for `run_on` like hosts for `hosts` (`Board::claim`,
  `max_runs`, pause, last poll < 60 s), waiting reason "waiting for runner <label>". A task bound
  to a runner (#105's `task_hosts`, extended to runners) sends every run there, whatever the
  agent's `run_on`; it waits for that runner, never runs on the server meanwhile. Two runs of one
  agent at once (a chat and a task, or two runners with one label) both upload memory: last upload
  wins, as for two concurrent local runs today.
- **sudo approvals**: `request_sudo` is a new MCP tool, offered only in task runs on runners, not
  in chats. It creates an approval with the command, reason, run and runner. It uses the existing
  decision route, but an inbox kind of its own, so that the admins are asked. A command is one line
  of printable ASCII (up to 1000 characters), so nothing in it can be hidden. The root helper gets
  it on its next poll. If the helper is not online, the call fails at once. Only a row in
  `sudo_commands` makes an approval a sudo request, never the tool name, which an agent can choose
  when it calls `approve`.
- **Paths**:
  `process_setup` and `write_mcp_config` take a `Place` (`Local` or `Runner { home }`) and render
  every path the run sees for that place; `stdio` connectors are dropped with a
  `connector_missing` inbox item; the briefing gets the Xcode note and "you have a screen: use
  `open` and `screencapture` to test GUI apps", how to click and type with `hyperhq ui`, and
  that `brew install` and a plain `npm install -g` fail.
- **Supervise**: `supervise` runs over a `RunProcess` that is either a local child or a remote run
  fed by the events route; stop actions become control messages. Watchdog, rate limits, events
  and progress are unchanged.
- **Chats** (`chat.rs`) use the same path; input goes through the poll answer.
- **Restart**: runs are requeued as today; a runner whose run the server no longer knows stops it.

### Release and CI

- `release-please.yml`: a macOS arm64 job builds `hyperhq` for `aarch64-apple-darwin` and
  `HyperHQ Runner.app`, attaches them with sha256.
- `ci.yml`: a macOS job runs the runner tests and a real `sandbox-exec` test of a rendered profile.

### Docs

- `docs/architecture.md`: §7 boundary on macOS (VM per Mac, Seatbelt per run, the LaunchServices
  limit), the runner protocol.
- `ops/README.md`: "A Mac as runner": `hyperhq mac setup`, the privacy step, update, reset, remove.
- `docs/manual.md`: `run_on:`, "waiting for runner", "let me test it" (open screen), what differs
  on the runner (connectors, network, Xcode sandboxes, resume).
- `TODO.md`: item 7 points to this spec; own IPSW image, Linux/Windows runners, Shortcuts, egress
  filter as new items.

## Evidence

Seatbelt, on the owner's MacBook Air M4 (macOS 27.0.1, Xcode 27.2, iOS 26.5 runtime),
2026-11-21:

- `xcodebuild` of a SwiftPM package under an outer `(allow default)` profile fails
  (`sandbox_apply: Operation not permitted`); with `-IDEPackageSupportDisableManifestSandbox=YES
  -IDEPackageSupportDisablePluginExecutionSandbox=YES ENABLE_USER_SCRIPT_SANDBOXING=NO` it
  succeeds, also under a write-restricted profile. `swift build` needs `--disable-sandbox`.
- `simctl boot`, `io … screenshot` and `xcodebuild test` on an iOS 26.5 Simulator work under the
  profile, once `/dev/ptmx` and `^/dev/ttys[0-9]+$` are allowed (else "Pseudo Terminal Setup
  Error"); as a non-GUI SSH user too.
- A real `claude -p` under the profile works only with `CLAUDE_CODE_TMPDIR` in the run dir (the
  CLI ignores `TMPDIR` and writes `/tmp/claude-<uid>`). Writes to `~` and reads of denied paths
  fail with EPERM.
- SBPL: last matching rule wins; paths must be real (`/private/var/folders/…`).
- SSH: a silent remote process survives a killed client (ppid 1); `ClientAliveInterval` off; the
  owner's `sshd_config.d` forbids forwarding (reasons against SSH-in, see Approaches).

- Setuid programs do not start under Seatbelt (macOS 27.0.1, SIP on, 2026-11-29; tried with `top` and `ps`,
  never with `sudo`): "Operation not permitted", even under `(allow default)`. With `(allow
  process-exec (literal "/usr/bin/top") (with no-sandbox))`, `top` starts. SBPL does not know
  `forbidden-exec-sugid`. Not checked in the VM yet (S5).

VM, 2026-11-22, Tart 2.42, `macos-tahoe-vanilla:26.6.2`, 6 vCPU, 10 GB, on the same MacBook:

- Boot to SSH in about 30 s; auto-login GUI session present.
- The vanilla image's APFS container is 44 GB; the recovery partition sits behind it, so
  `diskutil apfs resizeContainer` cannot use a larger disk, and deleting the recovery container is
  blocked by SIP. `simctl runtime add` (8.5 GB) then fails "disk is almost full" with 16 GB free.
  Cirrus' base and Xcode images run a guest daemon that grows APFS (their template waits for it).
- Copying Xcode through a `--dir` share breaks symlinks ("Xcode is damaged"); `tar` over SSH:
  3.9 GB in 2.5 min, signature valid. Xcode 27.2 needs macOS ≥ 26.6.
- GUI: a SwiftUI app built and started in the VM; after granting Screen Recording and
  Accessibility (to `sshd-keygen-wrapper` for the test) and allowing the "bypass private window
  picker" prompt, `screencapture` shows the app, System Events clicks its button (counter 14 →
  17) and reads its label. Before the grants: "could not create image from display" and "not
  allowed assistive access"; before Allow, other apps' windows are blank in the screenshot.
- Takeover: `open vnc://admin@192.168.64.2` on the Mac opens Screen Sharing to the VM; the owner
  logged in and clicked in it while the app ran.
- Build speed, clean `swift build -c release` of swift-argument-parser (2 runs each, a 77 GB
  image download running at the same time; one small package): Mac 10 cores 13.9 s, Mac `-j6`
  14.4 s, VM 6 vCPU 14.6 s.
- The window at 1920x1200 was too big; `--display 1280x800 --display-refit` fixed it.
- Vanilla has no shared clipboard (needs the guest agent): the owner could not paste into it.
- From inside the VM, the HyperHQ test server's `/health` over its tailnet name answers 200 and
  MagicDNS resolves: the Mac's Tailscale carries the VM's traffic (Tart's default NAT). Not tested:
  the same with the Softnet filter on.

Pending: iOS Simulator build and test in `macos-golden-gate-xcode:27.2` (downloading).

## Spike (before or during the build)

1. Runner as LaunchAgent of `admin` under `HyperHQ Runner.app`: Simulator, `open`,
   `screencapture`, System Events work; grants hold for children and survive a runner update.
2. `screencapture` and System Events from inside the Seatbelt profile.
3. iOS Simulator build and test in the Xcode image.
4. `tart suspend`/resume (needs `--suspendable`) and a laptop sleep with a run going; the
   lost-connection path.
5. Does the "bypass private window picker" prompt come back, and after how long?
6. `base` image with `--disk-size 140`: does APFS grow?
7. Two VMs at once (two runners on one Mac).
8. Softnet filter with the Mac's Tailscale: front reachable, rest of the tailnet and LAN not.
9. After the password change and a reboot: GUI session, login keychain, Screen Sharing and the
   guest agent still work.
10. Screen Sharing into a headless VM (`--no-graphics`); tested so far only with Tart's window.

## Testing

Linux unit tests: profile rendering (order, own dirs writable, other runs and token denied,
masks after the allows), path mapping for `Place::Runner`, `run_on` parsing and `grants_beyond`,
runner token scopes, pairing code expiry, job bundle contents. Scheduler tests with a fake runner
(the real `hyperhq runner` without `sandbox-exec`, a test-only switch) against `fake-claude`
over the real routes: a run streams, stops, uploads results; a silent runner requeues without an
attempt and the task waits for it; a reconnecting runner uploads before it takes work; a session
without exit report on a healthy runner counts as `Crashed`; a runner one protocol version behind
still runs, two behind waits; a missing CLI version waits; a folder-project task is refused; a
reviewer without `run_on` on a bound task runs on that runner; `request_sudo` creates an approval
and returns the helper's output, a denied one returns the refusal; a yes runs the command at most
once; the runner token and the root token do not work on each other's routes; the helper does not
follow links to the working directory; a command is stopped when its run ends; "agents may sudo"
forces `max_runs` to 1. No test runs as root, uses `sudo` or writes to `/etc`. macOS CI: the real
profile test.

## Estimate

About 10.5 days: runner protocol and worker integration incl. task binding 3, runner in the VM
(launcher, sandbox, clone, upload, cleanup) 2, root helper and sudo approvals 1.5, Mac client incl.
Softnet 2.5, runners page and open-screen link 0.5, tests and docs 1. Plus the spike.

Depends on #105 (`task_hosts`), still an open PR when this was written; the runner binding
extends it.

## Left to the builder

Exact route and table names, the job bundle layout, the UI wording, where the `Place` mapping
lives, how the launcher passes responsibility to the runner, the list of session processes the
cleanup keeps, and the Tart release to pin.
