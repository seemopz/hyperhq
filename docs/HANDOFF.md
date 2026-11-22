# Handoff

State on 2026-11-22, after a round of parallel sessions that cleared most open points (#100–#110).

## Where things are

- **Test VM**: Debian 13, company `home`, agents `atlas` (manager) and `scout`, plus test objects named `R3 …` to `R6 …`. The URL and the admin login are in the gitignored `.secrets` in the main checkout (`HYPERHQ_URL`, `HYPERHQ_ADMIN_*`). The last recorded deploy is `main` as of 2026-11-17 (up to #83); #84–#110 are not known to be on it.
- **External monitor**: Uptime Kuma on another host watches `/health` and alarmed on `systemctl stop hyperhq-front` (2026-11-20); setup in `ops/README.md` → "External health monitor".
- **Mac runner VM**: on the owner's Mac, the Tart VM `hq-ios` (stopped) and the macOS 27 Xcode image stay for the runner from the spec below.
- **Live-test log**: `docs/livetest-2026-11-16.md`, untracked on purpose because it names the real host and test repo.

## Merged on 2026-11-20 to 2026-11-22

- **Telegram**: slice 1 leftovers (#101); approvals, plans and mail drafts decided with inline buttons (#102, migration 032).
- **Remote hosts**: "waiting for host" as the dashboard's queue reason, a task bound to one host per label (`task_hosts`, migration 031), the 2026-11-19 review minors (#105).
- **Live-test points**: the `github` preset sends `default,actions` without `delete_repository` (#103); a refused credential is tried again every 30 minutes (#104).
- **Web**: Hypi follows other tabs and moves above a toast (#108); open questions on the task creator's timeline lane (#109); people's initials in a colour of their name (#110).
- **Run logs** keep 1 s polling; SSE streaming was dropped from the open points (#100).
- **Mac remote runner spec** (#106, `docs/superpowers/specs/2026-11-20-mac-remote-runner-design.md`): a Tart macOS VM on the owner's Mac, a runner inside it that dials out to HyperHQ, one Seatbelt sandbox per run. Not implemented yet (TODO item 7). The PR also bumped `url` to 2.5.9 for a security advisory.
- **Checks**: the real-CLI smoke test passed with claude 2.1.312 (#71 confirmed); `/health` snapshot ages were fine after 5 days.

## Waiting for you

- **Rotate secrets** once the work round is over: the API key, the subscription token, the Telegram bot token and the admin password appeared in plain text in an earlier session transcript.
- **Check delivery** of the e-mail notification test to the address in `MAIL_TEST_TO`.
- **Release**: release-please has PR #107 (0.4.0) open; merging it cuts the release. 1.0 still needs a license and the test company's week.
- **Remote hosts on a real Mac** (#98): `ops/mac-host-setup.sh`, Simulator over SSH, Screen Sharing; never run against a real Mac so far.
- **Deploy** the current `main` to the test VM (steps below) when you want the new features there.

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
