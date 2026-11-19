# Handoff

State after the overnight shift of 2026-11-16/17 (a live test on the test VM and fixes) and the design pick on the morning of 2026-11-17.

## Where things are

- **Test VM**: Debian 13, company `home`, agents `atlas` (manager) and `scout`, plus test objects named `R3 …` to `R6 …`. The URL and the admin login are in the gitignored `.secrets` in the main checkout (`HYPERHQ_URL`, `HYPERHQ_ADMIN_*`). It runs `main` as of 2026-11-17 (the tty rework design and every PR up to #83); no open PRs are mixed in.
- **Live-test log**: `docs/livetest-2026-11-16.md`, untracked on purpose because it names the real host and test repo. It holds rounds 1–5 with OK / BUG / NOTE lines.
- **Shift report**: `.claude/sleepless/reports/2026-11-16-live-test-fixes-more-test-rounds-designs.md`, also untracked.

## Merged tonight (#52–#79)

Briefing notes for decisions, restarts, answers and comment wakes. Inbox notices that name the credential and clear themselves. SMTP on port 465 for notifications. Ops docs on merge-less tokens and the two SMTP settings. Triage flow for agent leads. Stopped runs end `stopped`. UI hints and costs fixes. `get_task` shows sub-tasks with their status. Routine webhooks answer 429 with `Retry-After`. Agent identity in task runs and chats. @mention wakes. A person's Stop blocks the task. Reviewers are woken by answers, and a review without a verdict goes to a person. `mcp__hyperhq__*` is allowed in auto mode. e2e tests for attachments. Clearer agent wording. Inbox decisions are flushed when you leave the page. Costs by credential. A refused credential is skipped.

## Merged on 2026-11-17

- **Design**: the tty rework (#54), with key symbols (↵ ⎋ ⇧ ⌃) and a search at the top of the nav (`f`, ⌘K). #59 (fresh) is closed.
- **Your PRs**: #49 (click beside a popup closes it), #51 (`/etc/alternatives` in the sandbox), #70 (unknown service key message), #48 (admin menu and connector presets) and #50, re-landed as #82 because it targeted the #48 branch.
- **#48's merge lock**: the GitHub preset now saves `GITHUB_TOKEN_NO_MERGE` and `GITHUB_TOKEN` and sends `Authorization: Bearer secret:GITHUB_TOKEN`; connectors resolve the `Bearer` form with the same lock.
- **CI** (#81): pull requests that only touch `web/`, `docs/` or Markdown skip the Rust job.
- **#83**: the Claude access intro mentions refused credentials.

## Remote hosts (branch `feat/remote-hosts`, 2026-11-19)

Agents tied to SSH hosts by label, first a Mac with Xcode (`docs/superpowers/specs/2026-11-19-remote-hosts-design.md`, ops/README.md "A Mac as remote host"). Built and tested locally with a fake `ssh`; never run against a real Mac. Next: on a Mac, with your go, run `ops/mac-host-setup.sh`, check that the Simulator boots over SSH while you are logged in yourself, and try Screen Sharing into the agent user's session. The remote runner (agent CLI on the Mac) is TODO item 7.

## Waiting for you

- **Check delivery** of the test mail and the e-mail notification test to the address in `MAIL_TEST_TO`.
- **Rotate secrets**: the API key, the subscription token, the Telegram bot token and the admin password all appeared in plain text in the session transcript.
- **Re-run the real-CLI smoke test** with a logged-in CLI (`TODO.md`, open from the v1 shift) to confirm #71 live from a local checkout. On the VM, round 5 already saw no refusals.
- **Release**: release-please keeps its PR #3 open; merging it cuts the release.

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
