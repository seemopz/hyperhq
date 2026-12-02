# Spike: launcher, privacy grants and builds in the macOS VM (S4b)

Status: **the launcher concept works; four results contradict the spec** (see "Against the spec").
Run on 2026-11-29 in the existing Tart VM `hq-ios` (`macos-golden-gate-xcode:27.2`, macOS 27.2
26B123, Xcode 27.2, 6 CPUs, 10 GB). SIP and Gatekeeper were already off in this VM, so the results
on privacy grants only hold for a VM set up like this one.

Setup: launchd (`gui/501`) → an ad-hoc signed launcher app in `/Library/HyperHQ` (root-owned) → a
child standing in for the runner → `sandbox-exec` with the profile from `seatbelt_profile`. No
grants came from the shell used to drive the test (`tart exec`). The user clicked every prompt.

## Results

| Question | Result |
|---|---|
| Responsible process | the launcher, for itself and for its child (`launchctl procinfo`) |
| Grants reach a sandboxed grandchild | yes: a probe without its own entry reads labels, presses a button and sees both grants |
| `open`, `screencapture` in the profile | work; screenshots show other apps' windows |
| Child replaced (other cdhash), same launcher process | both grants stay |
| Launcher changed (other cdhash) | **both grants are lost**; with the original build back, both return without a click |
| Same launcher source built again on the same Mac | same cdhash (twice); other toolchains not tried |
| `launchctl bootout` | ends the launcher, **not the child** (own process group), so two runners could poll with one token |
| Running launcher sees a new grant | Accessibility: yes, without a restart. Screen Recording: not known (restarted before checking) |
| git, SwiftPM build and test (`--disable-sandbox`), local npm, Xcode build for macOS and iOS | work with Homebrew read-only (profile with the parent-folder fix below) |
| iOS test in the Simulator | the test passes, then **`xcodebuild` hangs** (see below) |
| `npm install -g` | fails (`EPERM`, prefix `/opt/homebrew`); with `--prefix` in the run's home it works |
| `brew list` in a run | fails; cause not narrowed down |

Not tested: Rust (not in the image), the real `claude` CLI, typing into apps, a connected Screen
Sharing session, whether the window-picker prompt comes back (spike item 5), cloning a real
repository, and the runner itself (the child was a stand-in).

## Against the spec

1. **The signal rule hangs iOS tests.** `xcodebuild` sends SIGKILL to `xctest`, which is not in
   the run's sandbox. The profile denies it (`deny(1) signal others [xctest] signum:9`), and
   `xcodebuild` then waits forever. Same test: 70 s without a sandbox, 72 s with the profile
   without its two signal rules, killed after 240 s with them. Allowing signals would let a run kill
   the runner or the launcher.
   **Follow-up the same day, after the review:** allowing only SIGKILL to leave the sandbox was
   enough for this test (one SwiftPM package on one simulator; other Xcode flows are untried; a
   denied signal would show in the log as above). The same test (with warm caches) passed twice (34 s, 20 s; 20 s without a sandbox), and
   the log showed no denied signal. Right after that, the old rules still hung: killed after 100 s,
   with the same denied SIGKILL in the log.
2. **System Events does not work from any sandbox we tried.** Error -10004, even under
   `(version 1)(allow default)`, so a profile change cannot fix it. Outside the sandbox it works. The
   Accessibility API works inside the sandbox. The spec and `MAC_NOTE` tell agents to use `osascript`.
3. **The image runs a root daemon from a file `admin` owns.**
   `org.cirruslabs.tart-guest-daemon` runs `/opt/homebrew/bin/tart-guest-agent` as root. A process of
   `admin` outside the sandbox (the known LaunchServices limit) could replace that file and become
   root when the daemon next starts. This comes from reading the files; it was not tried.
   The spec expects runs to stay without root once passwordless sudo is gone.
4. **Ending every `admin` process started during a run is too broad.** In about 90 s of idle time,
   macOS started eight processes of its own. After the builds, 344 new processes were running, 312
   of them belonging to the booted Simulator. `xcrun simctl shutdown` took that run's 251 Simulator
   processes down to 5 (Xcode's own services) in 0.9 s. Xcode helpers such as `SWBBuildService` run
   in process groups of their own, so killing the CLI's group misses them.

Two smaller gaps:

- **Shared caches are not used.** `HOME` is per run, so npm writes its cache to the run's home, not
  to the shared `~/.npm` the profile allows. cargo, rustup and pnpm still need checking.
- **The pane's name is not stable.** The Accessibility pane is titled "Device Control and Data
  Access" here. The `?Privacy_Accessibility` URL still opens it.

## Bug in the merged S4a profile

The `subpath` denies on `~/hyperhq/{runs,tasks,chats,memory}` also block reading the metadata of
those four folders, which are the parents of the run's own folders. `cd` fails with "Not a
directory" and `realpath` with "Operation not permitted", even in the run's own task folder. Adding
`file-read-metadata` for exactly those four folders (`literal`, after the deny block) fixed both.
Listing `tasks/`, listing or stat-ing another task and reading the token stayed blocked.

## Other findings

- **Grants, one at a time.** Asking for both at once does not work well: there is one settings
  window. Two more prompts came later, both naming the launcher: control "System Events" (before
  the click) and bypassing the window picker (after it).
- **No fully automatic grants.** According to github.com/apple/device-management (2026-11-29):
  - A PPPC profile needs user-approved MDM and cannot allow Screen Recording, only deny it.
  - The macOS 27 declaration `com.apple.configuration.app.settings` needs a supervised device.
    It can suggest Accessibility, but the user has to confirm. It has no key for Screen Recording
    that we found.
- **Telling whether the owner is using the VM.** With Tart's window there is no Screen Sharing
  connection to detect. `HIDIdleTime` (`ioreg -c IOHIDSystem`) matched the user's last clicks, and
  the probe's Accessibility clicks did not reset it. Synthetic key and mouse events were not tested.
- **PATH.** The login shell runs `brew shellenv` and puts `~/Library/pnpm`, which runs may write,
  ahead of the system folders. Anything outside the sandbox needs absolute paths. `darwin_dirs()`
  still finds `getconf` through PATH.
- **Disk and updates.** The host's free space went from 51 GB to 20 GB, then back to 29 GB, while
  the VM image grew from 93 GB to 112 GB. Software Update listed macOS 27.2.1, and Preboot used
  19 GB. A prepared update probably explains part of this, but Preboot was not measured before
  the boot.
- **Apps that come back.** After the VM was restarted for that follow-up, `Counter.app` from the
  spike's task folder was running again: parent launchd, started at boot, not by us. Probably macOS
  reopening apps at login; not confirmed. If so, an app a run opened outlives the run.
- **Simulators with two displays** (`iPhone Duo`) need `simctl io … screenshot --display=`.

## The real runner on the VM (S4b-2, same day)

The real runner under the new launcher app, against a test server on the Mac that only the VM's
network reaches. A shell script stood in for the `claude` CLI, so every run was a real sandboxed
run without credentials.

| Question | Result |
|---|---|
| Grants in a sandboxed run, launcher with the hardened runtime | work (reading, a click, a screenshot), also right after both entries were added, without a launcher restart |
| Launcher replaced | **the old entries stay, look switched on and do not count** (tccd: "Failed to match existing code requirement"). Switching Screen Recording on did not help. Removing (−) and adding both entries again did |
| `launcher --status` | from `tart exec`: the guest agent's grants; through `open`: its own |
| `open --env HOME=…` on the launcher | neither `HOME` nor another variable gets to the runner; the second runner stops at the lock |
| `DYLD_INSERT_LIBRARIES` with SIP off | **the hardened runtime does not stop it**, a `__RESTRICT` section does |
| `launchctl bootout` during a run | all gone after 0.4 s; the run goes on later without using an attempt. The next runner cleans up first |
| A run kills the launcher (SIGKILL) | launchd starts another. The old runner stops and leaves the new one alone; the run goes on without using an attempt |
| A run kills the runner | the launcher starts another, which ends the CLI left behind and cleans up. After about 33 s the server counts the run as crashed; the retry succeeded |
| Cleanup | ends apps a run opened, stubborn processes and one that starts another when told to end. Afterwards, only Apple services were new |
| Three leftover loops of `pkill -9 -x hyperhq-procs` | the cleanup still gets through and ends them |
| `hyperhq-procs` cannot run | the runner says why, keeps the note and takes no work. Once fixed, it cleans up and goes on by itself |
| Root's marker | protects what is open; `admin` cannot write its folder |
| iOS test, then a simulator booted by hand | the test passes (35 s; 31 s in the final run), the simulator is shut down, nothing blocks the runner |
| Clean shutdown after a cleanup | the app that was ended stays away (one try). TextEdit, Terminal and others come back, so macOS reopens apps at login. Launcher and runner start by themselves |
| A 4.7 MB screenshot as a result | refused at first (413, see below), complete after the fix (same SHA-256) |

Also found:

- **Results over 2 MB were lost** (since S2b/S3). The worker read at most 2 MB (axum's default), but
  a runner sends parts of up to 8 MiB and skips what the server refuses. Fixed.
- **`tart stop` seems to cut the VM off.** After one, recent writes were missing: a result file was
  empty, a log line was gone, and a finished run's note was back (the runner dropped it, because
  the machine had started again). `sudo /sbin/shutdown -h now` inside the VM avoided this.
- **Xcode asks about "External Agent Access"**, with "Always" preselected. Xcode runs outside a run's
  sandbox, so a run might act through it (not tried). The owner chose "Never". `xcodebuild` worked
  before and after that.
- `pgrep` skips its own parents. A run has to use `pgrep -a` to find the runner and the launcher.

Not tested: the real `claude` CLI, cloning a real repository, Rust, pnpm, MCP under Seatbelt, an SSH
session during a cleanup, `launchctl submit`, code loaded into an Apple service with SIP off, and
`--request accessibility` (`--request screen` opened macOS' prompt process).

## Sudo approvals on the VM (S5, 2026-12-01)

The release build of `7229061` as runner and as root helper (a LaunchDaemon, really root), against
a test server on the Mac that listened only on the VM network's address (`192.168.64.1`, plain HTTP
with `allow_http = true`). A script stood in for the `claude` CLI: it ran the task's description in
the run's Seatbelt sandbox and called `request_sudo` through the real `mcp-stdio` (the last row
before the sudoers one is a single run with the real CLI). The LaunchAgent
stayed disabled; the launcher was opened by hand. macOS 27.2 (26B123), SIP off.

| Question | Result |
|---|---|
| A setuid program under `(allow default)` | **`top` does not start** ("Operation not permitted", exit 71). Without the sandbox it does, and `/usr/bin/true` starts with the same profile. `sudo` itself was not tried |
| `id -u; pwd`, allowed | `0` and the run's task folder; the result was confirmed as delivered |
| Denied | the agent gets the reason, nothing ran |
| `admin` against the helper | can neither read the token, nor list its folder, nor signal the helper (`kill -9`: not permitted) |
| Task folder replaced by a link after the yes, before the start | refused ("could not start: … ENOTDIR"), nothing ran in either folder. The helper was held with SIGSTOP for the swap. This was the task folder, not `repo` |
| Stop during a root command that ignores SIGTERM | gone after 11.2 s (SIGKILL). 0.7 s after the stop, the runner said "an approved command is still running". The command ended at 06:41:45.015 UTC, and the next run's `results` folder is from 06:41:45 (whole seconds). The server already showed that run as `running`: that only means it was assigned |
| `kill -9` from a run on root's command | "Operation not permitted"; the command finished normally |
| `launchctl bootout` of the helper during a command, then `bootstrap` | the command is gone after 0.1 s, and the agent is told "stopped: the helper was stopped". It ran once, and the new helper did not start it again |
| Nobody answers for 4 minutes | the run ends after 240 s (`waiting_human`) and the task is `blocked`. The later yes wakes the agent, and the same call runs the command and returns its output |
| The helper after a boot | runs by itself, as root |
| A line whose first word is `brew` | runs as `admin`: uid 501, effective gid 80 (`admin`), with `HOME=/Users/admin` and the fixed `PATH`. `id` printed real gid 20 and `admin`'s usual groups; whether the process still has those groups was not checked |
| `brew install hello` | works (19 s), and `hello` runs. Its folder belongs to `admin:admin` |
| `cd . && brew --version` | runs as root; `brew` is not found (exit 127), because Homebrew is not in root's `PATH` |
| `cd . && /opt/homebrew/bin/brew install hello` | runs as root; Homebrew refuses (exit 1) |
| Stop during an `admin` command that ignores SIGTERM (its line starts with `brew --version`) | gone after 11.2 s (SIGKILL), with the same "blocked" message after 0.7 s. It ended at 11:07:27.74 UTC, and the next run's script ran at 11:07:28 |
| `kill -9` from a run on an `admin` command | it ends, and the agent is told "Ended by signal 9". Nothing is left running, and the runner is not blocked |
| One run with the real CLI (Claude Code 2.1.309 from the image, `haiku`, a subscription token), allowed after 230.5 s | **the output came back in the same call**, 232 s after the CLI's start, and was confirmed as delivered 2 ms after the command ended. The CLI sent a `tool_progress` event every 30 s, nothing moved to the background, and no permission prompt was needed. One run, one request |
| `/etc/sudoers.d/admin-nopasswd` before and after, on each test | the same: `root:wheel`, 0640, 30 bytes, SHA-256 `e95ba43a50c364ccaf480a070938bf46665fbc39c61351ba1460ddb774ab43d1` |

**`brew install` does more than install.** The approved `brew install hello` also updated Homebrew
itself (7.0.11 to 7.0.18) and 6 taps, put local changes in the `tuist` tap into a git stash (left
there), and ran its periodic cleanup. That deleted 17 entries, all in `~admin`'s Homebrew cache and
logs, over 800 MB (among them the downloads of `claude-code`, `codex` and `kiro-cli`; the programs
stayed). The only package that was added is `hello`. A yes to `brew install` covers all of this. The helper
clears the environment, so `HOMEBREW_NO_AUTO_UPDATE` and `HOMEBREW_NO_INSTALL_CLEANUP` are not set.

After the first tests, the helper's log contained none of the test commands searched for.

Not tested: a stop during a real `brew` download or install, a process's groups as `admin`, `repo`
itself as the link, a lost answer on the VM, "agents may sudo", HTTPS, and with the real CLI
anything but that one run (a request nobody answers, a denial, a stop).

## `hyperhq ui` on the VM (S5b, 2026-12-02)

`hyperhq-ui` from `feat/runner-ui`, called by path from a folder in `~admin` (not installed into
`/usr/local`; that `hyperhq ui` finds it next to the binary is tested in CI). The S5 runner and
launcher, a test server on the Mac that listened only on the VM network (plain HTTP), and a script
standing in for the `claude` CLI that ran commands inside one sandboxed run. A small SwiftUI app
wrote what it received to a file. macOS 27.2, SIP off.

| Question | Result |
|---|---|
| Key events from inside the sandbox | **arrive** (`ui type`, `ui key`), also with another app in front. Menu shortcut `cmd+k` and `cmd+a`, `tab`, `return`, `delete` work |
| Text | `Grüße €😀 日本 "q"` arrived exactly; a newline submits a field |
| `ui tree` | 0.05 s `apps`, 0.4 s the test app, 1.7 s System Settings (180 lines), 2.2 s Finder (139 lines), 7 s Device Hub. No app was reported as not answering |
| `ui click` | buttons and menu items press. A text field has no press action: **changed** so that it gets the keyboard focus |
| `ui set` | showed the new value, but **a SwiftUI app did not take it over** unless the field had the focus: `set` now focuses first |
| Two fields without a title | looked the same: **changed**, the placeholder is shown and part of the ref |
| Stale ref, not pressable element | refused with a message |
| iOS Simulator (Xcode 27.2 calls the app "Device Hub") | **not from a run alone:** `ui tree` shows Device Hub's own controls, not the iOS app on the screen (6 tries over 30 s on a freshly booted simulator) |

**The iOS elements and the sandbox.** Two results are solid: in six tries inside the run the tree had
75–76 lines and no iOS element, and after one query by an unsandboxed process with the grant (the
guest agent) the same run listed them (e.g. `Button id="com.apple.settings.general"`). Pressing them
was not tried. **Which sandbox rule matters is not known.** From a fresh state, the guest agent under
`(allow default)` got them on its third query (about 8 s). With the run's own profile (five tries),
and with sandboxes that only denied signals (four), writes (four) or reads of one folder (three, then
the next call did not return), they did not appear. Those later tries printed only a match count, so
a failed read also shows as 0, the VM was already heavily loaded, and no unsandboxed control
followed. No denial for the client showed in the sandbox log. `MAC_NOTE` says that clicking and
typing do not work inside the Simulator.

**Load and disk.** With the iOS simulator booted (three boots in this session) the VM's load average
went above 500 (about 125 runnable simulator processes), and one `tree` call did not return. `simctl
shutdown all` brought the load down. The cause was not examined. Free space on the VM's disk fell
from 22 to 19 GB; the Mac's fell from 50 to 21 GB, of which the image's growth (112 to 115 GB) explains
only a part.

Not tested: a run with the real `claude` CLI calling `hyperhq ui`, the installed layout in
`/usr/local/hyperhq/bin`, pressing anything inside the Simulator, an XCUITest, apps other than the
test app (the others were only read), and two apps with the same name.

## Left in the VM

After S5b: `~admin/hyperhq-install/s5b` has `hyperhq-ui`, the test app, the stand-in, a probe
program and the scripts that were run (`q/`). `~admin/hyperhq/runner.toml` and `token` are the S5
ones again (copies as `*.before-s5b`). The S5b task, memory and results folders are still there,
and `/tmp/s5b-app.log` unless macOS removed it. Booted simulators were shut down. The launcher was
opened by hand and quit; the LaunchAgent and the root helper stayed disabled. Nothing was installed
as root, and the VM was shut down from inside.

After S5: the new runner in `/usr/local/hyperhq/bin/hyperhq` (the one before is
`/usr/local/hyperhq-vmtest/backup-s5/hyperhq`) and the stand-in in `/usr/local/hyperhq-vmtest/s5`.
**The root helper is switched off** (`launchctl bootout` and `disable`), but still installed:
`/Library/LaunchDaemons/dev.hyperhq.root-helper.plist`, its files in `/usr/local/hyperhq/root`, its
log in `/var/log/hyperhq-root-helper.log`. Its `root.toml` still names the test server over plain
HTTP: whatever answers on `192.168.64.1:8471` on the Mac could have commands run as root in the VM.
Pair it with a real server over HTTPS before `sudo launchctl enable system/dev.hyperhq.root-helper`.
`~admin/hyperhq` has a new `runner.toml` (with the stand-in, also as `runner.toml.s5-standin`) and
token; the old ones are next to them as `*.before-s5`. `~admin/hyperhq-install/s5`
has the copied files. `/private/tmp/s5-target` and the link `/private/tmp/s5-link-…` are from the
swap test (macOS may remove them). The Homebrew test added `hello`, the newer Homebrew and taps and the stash
in the `tuist` tap. The LaunchAgent is still disabled, and `/etc` was not changed.

After S4b-2: `/Library/HyperHQ` has the new launcher (cdhash `4b753ab0…`, with both grants). The two
earlier ones are in `/usr/local/hyperhq-spike/launcher-backup` and `launcher-backup2`. The runner
and `hyperhq-procs` are in `/usr/local/hyperhq/bin`, the LaunchAgent is installed but disabled
(`launchctl enable gui/501/dev.hyperhq.runner` turns it on again). Test files are in
`/usr/local/hyperhq-vmtest` and `~admin/hyperhq-install`. The spike's `~admin/hyperhq` is now
`~admin/hyperhq-old`; the new one has `cleanup = true` and a token for the test server only.

Before that: `/Library/HyperHQ` (original launcher, cdhash `694f43de…`, with both grants),
`/usr/local/hyperhq-spike`, `~admin/hyperhq` (fake token), `~admin/hyperhq-spike` and the builds'
DerivedData. The follow-up added its profile, scripts and logs to `~admin/hyperhq/tasks/t1/{b,d}`
and `~admin/hyperhq-spike`. We set nothing up to start at boot, but `Counter.app` came back after a
restart (see above) and was still running when the VM was stopped. The VM is stopped, and nothing in it was deleted on
purpose. Its settings were not changed apart from the prompts and switches the user approved.
