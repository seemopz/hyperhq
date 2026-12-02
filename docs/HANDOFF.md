# Handoff

State on 2026-12-02.

## Agent permission mode (2026-12-02, branch `feat/agent-permission-mode`, not merged)

`permission_mode: manual | auto | bypass` per agent. Usage: `docs/manual.md` → "Permission approvals"; design: `docs/superpowers/specs/2026-12-02-agent-caution-level-design.md`.

**Upgrade notes**

- Existing agents are `auto`. A block by auto mode now files a card, blocks the task and ends the run; before, the agent got the reason and went on.
- Migration 039 (after main's 037 and 038). Approvals of Bash and file tools filed before the upgrade no longer match, so the same call raises one new card.

**Live check on the Linux test VM** (2026-12-02, build `cf50f3b`, Claude Code 2.1.326; ask the owner before deploying again)

1. `auto`: a blocked command raises a card; Allow runs it once, Deny never. Passed, with a temporary `autoMode.hard_deny` test rule (the stock classifier did not block the commands tried).
2. `manual`: a yes within 4 minutes continues the same run. Passed (waited 119 s with a 1 minute silence timeout).
3. `manual`: a late yes on an Edit applies the approved text. Passed; the woken run repeated an approved Write, which raised a second card.
4. `bypass`: starts inside bubblewrap; `git push` without `may_push` is refused. Passed. A push from a script was not tried.
5. A web tool allowed after a late yes runs. Passed.

**Changed after that check** (not deployed): a Bash yes counts once, an unused file yes ends with the woken run, a no holds 24 h; review and triage runs and runners without a sandbox run `bypass` agents in `auto`; a failed `PreToolUse` hook denies the call. Checked with the unit tests and the real-CLI test `permission_hooks` on macOS (2.1.312), including an `ask` rule after the hook's yes. The VM check of these needs the owner's go (the hook's `${tool_use_id}` is verified on 2.1.312 only).

**Not verified**: `bypassPermissions` end to end on macOS, a push from a script under `bypass`, runs on the Mac runner. A hook the CLI never reaches (server not connected, timeout) still lets a call run; `onFailure: "block"` needs a newer CLI per the docs (not checked).

**Left from the review of that change**: should a CLI ever send a hook-allowed `ask`-rule call to the classifier instead of the prompt tool, `PermissionDenied` would file another card although the person said yes. On 2.1.312 it goes to the prompt tool (`permission_hooks`).

**Follow-ups** (not yet in `TODO.md`)

- `src/worker/sudo.rs` still has the "yes while the run is stopping" window that was fixed for approvals: it does not read the scheduler's stopping mark.
- The `mcp-stdio` bridge forwards one call at a time, so a waiting prompt holds the run's other HyperHQ calls.
- A resume fallback drops the mention trigger, so a non-assignee's mention with `session: resume` whose resume fails is never answered (older than this branch; found by reading, not reproduced).
- An admin can still edit a personal agent to `bypass`, or apply a proposal that does; only creating one from a template is refused.

## Where things are

- **Release**: 0.4.0 is out (2026-12-01, Linux and macOS assets). release-please has PR #128 (0.4.1) open.
- **Test VM**: Debian 13, company `home`, deployed on 2026-12-02 with `main` at `e2a60e1` (#127; it reports 0.4.0). Agents `atlas`, `scout`, `r3-ops-lead` and `r3-ops-worker`, plus test tasks named `R… …`. No remote host and no runner is set up there. The URL and the admin login are in the gitignored `.secrets` in the main checkout (`HYPERHQ_URL`, `HYPERHQ_ADMIN_*`).
- **External monitor**: Uptime Kuma on another host watches `/health` and alarmed on `systemctl stop hyperhq-front` (2026-11-20); setup in `ops/README.md` → "External health monitor".
- **Mac runner VM**: on the owner's Mac, the Tart VM `hq-ios` (stopped) and the macOS 27 Xcode image.
- **Live-test log**: `docs/livetest-2026-11-16.md`, untracked on purpose because it names the real host and test repo.

## Merged from 2026-11-29 to 2026-12-02

- **Mac remote runner** (TODO item 7), slices S1 to S5: remote runs and pairing (#113, #115, #116), the `hyperhq runner` program (#117), Seatbelt per run (#118), fixes from the VM spike, launcher, cleanup and macOS release (#121, #122), sudo approvals with a root helper (#124). Design and plan: `docs/superpowers/specs/2026-11-20-mac-remote-runner-design.md`, `docs/superpowers/plans/2026-11-22-mac-remote-runner.md`; VM results in `docs/spikes/mac-runner-vm.md`. S5b (#138) and the S5 open points (#139) followed. S6 (`hyperhq mac`) is on branch `feat/mac-client`, tested with fake tools only: run the VM checks (plan 6.8) with the owner before relying on it. Open: S7 (runners page and docs).
- **Telegram**: gate, agent-change and delivery-review buttons, answering without a reply, chat with an agent (#114, #119, #120); the poll offset is persisted (#123).
- **Web and notifications**: blocked agents on avatars (#123), decision cards for `ask_human` (#125), sub-task notices through the coordinator (#126).
- **Chat**: a chat start whose request is dropped now finishes (#127).

## Remote hosts on the test VM (checked 2026-12-02, `e2a60e1`)

- A temporary host pointed at the VM's own sshd. HyperHQ's probe reported it down (`Permission denied (publickey)`) without an authorized key and reachable with one.
- A real run (`scout`, task `R7 remote host check`) in bubblewrap: `ssh -F "$HYPERHQ_SSH_CONFIG" <label> true` logged in (exit 0), and `git ls-remote` reached the host through `GIT_SSH_COMMAND`.
- Limits: loopback only, and the key allowed a single fixed `echo`, so no real command, file copy or repository was tried. The VM's firewall has no per-user outgoing rules, so nothing there limits where `hq-home` may connect.
- `rsync` is not installed on the VM, so agents cannot use it there (now listed in `ops/README.md`).
- The host, its key and the `authorized_keys` line are removed and `scout`'s AGENT.md is restored; the task remains.

## Waiting for you

- **Rotate secrets** once the work round is over: the API key, the subscription token, the Telegram bot token and the admin password appeared in plain text in an earlier session transcript.
- **Release**: merging #128 cuts 0.4.1. 1.0 still needs a license and the test company's week.
- **Remote hosts on a real Mac** (#98): `ops/mac-host-setup.sh`, Simulator over SSH, Screen Sharing; never run against a real Mac so far.

## VM changes outside the repo

- `/etc/hyperhq/hyperhq.toml`: `[notify]` with `public_url`, `telegram_bot_token_file` and `[notify.smtp]` (port 465, `password_file`). Backups: `hyperhq.toml.bak-20261115` and `hyperhq.toml.bak-smtp`.
- `/var/lib/hyperhq/telegram.token`, `/var/lib/hyperhq/smtp.password` (hyperhq, 0600).
- `/usr/local/bin/github-mcp-server` v2.1.0, from the official release with its checksum verified.
- The Tailscale host was renamed from `vm-hyperhq` to `hyperhq-test`.
- Old data: `/var/lib/hyperhq.bak-20261115` and `…-2`. Admin snapshots: `/var/lib/hyperhq/admin-snapshots/before-update-*`.

## Deploying an integration build to the VM

1. In a scratch worktree: `git reset --hard origin/main`, then `git merge` each PR branch you want included.
2. Run `pnpm build` in `web/`.
3. Make a `git bundle` of the branch and `scp` it with a tarball of `web/dist` to the VM.
4. On the VM, in `~/src/hyperhq-check`: `git fetch <bundle> <branch>:<branch>`, check it out, then `cargo build --release -p hyperhq`.
5. Install the UI with `sudo sh ops/install.sh --web <dist>`.
6. Install the binary with `sudo hyperhq --config /etc/hyperhq/hyperhq.toml admin update target/release/hyperhq`.

Reload open browser tabs after a deploy.
