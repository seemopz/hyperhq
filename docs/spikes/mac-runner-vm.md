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

## Left in the VM

`/Library/HyperHQ` (original launcher, cdhash `694f43de…`, with both grants),
`/usr/local/hyperhq-spike`, `~admin/hyperhq` (fake token), `~admin/hyperhq-spike` and the builds'
DerivedData. The follow-up added its profile, scripts and logs to `~admin/hyperhq/tasks/t1/{b,d}`
and `~admin/hyperhq-spike`. We set nothing up to start at boot, but `Counter.app` came back after a
restart (see above) and was still running when the VM was stopped. The VM is stopped, and nothing in it was deleted on
purpose. Its settings were not changed apart from the prompts and switches the user approved.
