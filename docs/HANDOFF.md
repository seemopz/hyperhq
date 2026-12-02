# Handoff

State on 2026-12-02.

## Agent permission mode (2026-12-02, branch `feat/agent-permission-mode`, not merged)

`permission_mode: manual | auto | bypass` per agent. Usage: `docs/manual.md` → "Permission approvals"; design: `docs/superpowers/specs/2026-12-02-agent-caution-level-design.md`.

**Upgrade notes**

- Existing agents are `auto`. A block by auto mode now files a card, blocks the task and ends the run; before, the agent got the reason and went on.
- Migration 039 (after main's 037 and 038). Approvals of Bash and file tools filed before the upgrade no longer match, so the same call raises one new card.

**Live check on the Linux test VM** (ask the owner before deploying)

1. `auto`: a blocked command raises a card; Allow runs it. Not run.
2. `manual`: a yes within 4 minutes continues the same run; the silence timer does not stop it while waiting. Not run.
3. `manual`: a late yes on an Edit applies the approved text. Not run.
4. `bypass`: starts inside bubblewrap; `git push` without `may_push` is still refused. Not run.
5. A web or connector tool allowed through the `PreToolUse` hook runs. Not run.

**Not verified against the real CLI**: `manual` and `bypassPermissions` end to end through HyperHQ, bubblewrap on Linux, whether the silence timer pauses while a permission prompt waits (matters for agents with `silence_timeout_min` from 1 to 4). The modes and hooks were only tried on Claude Code 2.1.312; a newer CLI may change hook input or the auto mode texts. Runs on the Mac runner are unverified too.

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

- **Mac remote runner** (TODO item 7), slices S1 to S5: remote runs and pairing (#113, #115, #116), the `hyperhq runner` program (#117), Seatbelt per run (#118), fixes from the VM spike, launcher, cleanup and macOS release (#121, #122), sudo approvals with a root helper (#124). Design and plan: `docs/superpowers/specs/2026-11-20-mac-remote-runner-design.md`, `docs/superpowers/plans/2026-11-22-mac-remote-runner.md`; VM results in `docs/spikes/mac-runner-vm.md`. Open: S5 leftovers, S5b (click command), S6 (`hyperhq mac`), S7 (runners page and docs).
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
