# Cutover: the homelab moves from Paperclip to GuildHQ

Spec §19. Nothing is imported from Paperclip; agents are rebuilt by hand. Paperclip keeps running until the switch and stays installed afterwards. Every step on `vm-agents` needs the owner's go.

## 0. Before anything

- [ ] `sudo sh ops/spikes/sandbox-check.sh wb-test` prints `RESULT: sandbox feasible` (otherwise decide: `sandbox = "off"` with the known risk, or an AppArmor profile for bwrap).
- [ ] A `claude setup-token` token for GuildHQ (its own login, not Paperclip's).
- [ ] Proxmox Backup Server has a fresh backup of `vm-agents`.
- [ ] Release build of the commit to deploy, on Linux (see `ops/README.md` "Install"): `cargo build --release -p guildhq`, `cd web && pnpm build`.

## 1. Install next to Paperclip

1. `sudo sh ops/install.sh --binary target/release/guildhq --web web/dist --company test` (creates `guildhq`, `guildhq-sock`, `wb-test`, units, `/etc/guildhq/guildhq.toml`).
2. In `/etc/guildhq/guildhq.toml`: `[limits] global_tasks = 2` while both systems share the subscription (the limit holds per company: once `home` runs next to `test`, set it to 1, or pause `test`'s agents); `sandbox = "bwrap"` (the UI is in `/usr/local/share/guildhq/web`, the default `web_dir`).
3. Copy the nftables rules of `pc-home` for `wb-test` (later `wb-home`), `systemctl reload nftables`.
4. `admin cli-install <version>` with the token in the environment (the probe must pass).
5. First admin, account, company: see `ops/README.md` "First start". Store the token as company secret `CLAUDE_CODE_OAUTH_TOKEN`.
6. `systemctl enable --now guildhq-front guildhq-worker@test`; `tailscale serve` for the UI.
7. Acceptance checklist in `ops/README.md` — every box ticked.

## 2. Test company (at least a week)

- Recreate two or three low-risk homelab agents in `test` (read-only jobs: reports, checks).
- Watch: `/health` in the uptime monitor, the inbox, costs against the budget, run protocols.
- Exercise once each: a question to a person, an approval, a stop, a worker restart during a run (`systemctl restart guildhq-worker@test`: the run drains or is requeued, never failed), `sudo guildhq admin update target/release/guildhq` with a fresh build, `sudo guildhq admin snapshot`.
- Anything odd goes into the GuildHQ repo as an issue before moving on.

## 3. Homelab company

1. `install.sh --company home` first (creates `wb-home`), then `admin company-add home --account main`, nftables of `pc-home`.
2. Rebuild each homelab agent from its Paperclip definition by hand (AGENT.md), with budgets and `may_*` rights no wider than in Paperclip. Secrets go in as company secrets; `GITHUB_TOKEN_NO_MERGE` for agents without `may_merge`.
3. Projects with their repositories or folders; routines (cron) re-entered and **left disabled**.
4. People: members, roles, team leads; notification channels per person.
5. Optional mirrors: Deck board and documents folder (`Company → Nextcloud Deck mirror`).

## 4. Parallel run (a few days)

- New work goes to GuildHQ; Paperclip finishes what it has. No routine runs in both.
- Daily: inbox empty or understood, no `run_failing`, costs plausible.

## 5. Switch

1. Enable the GuildHQ routines.
2. `systemctl stop paperclip-home` (unit name as installed) and `systemctl disable` it. Leave it installed.
3. Raise `global_tasks` back to 4 once Paperclip uses no runs.
4. Note the date in the wiki.

## Going back

- Within the parallel run: disable the GuildHQ routines, `systemctl start paperclip-home`.
- After a bad GuildHQ update: `guildhq admin rollback` (binary), `--restore /var/lib/guildhq/admin-snapshots/before-update-<time>` if a migration ran (work since the snapshot is lost).
- Total failure: restore `vm-agents` from Proxmox Backup Server.
