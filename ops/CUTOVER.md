# Cutover: the homelab moves from Paperclip to HyperHQ

Spec §19. Nothing is imported from Paperclip; agents are rebuilt by hand. Paperclip keeps running until the switch and stays installed afterwards. Every step on `vm-agents` needs the owner's go.

## 0. Before anything

- [ ] A `claude setup-token` token for HyperHQ (its own login, not Paperclip's).
- [ ] Proxmox Backup Server has a fresh backup of `vm-agents`.
- [ ] Release build of the commit to deploy, on Linux (see `ops/README.md` "Install"): `cargo build --release -p hyperhq`, `cd web && pnpm build`.

## 1. Install next to Paperclip

1. `sudo sh ops/install.sh --binary target/release/hyperhq --web web/dist --company test` (creates `hyperhq`, `hyperhq-sock`, `wb-test`, units, `/etc/hyperhq/hyperhq.toml`).
2. `sudo sh ops/spikes/sandbox-check.sh wb-test` prints `RESULT: sandbox feasible` (otherwise decide: `sandbox = "off"` with the known risk, or an AppArmor profile for bwrap). It needs the user `wb-test` from step 1.
3. In `/etc/hyperhq/hyperhq.toml`: `[limits] global_tasks = 2` while both systems share the subscription (the limit holds per company: once `home` runs next to `test`, set it to 1, or pause `test`'s agents); `sandbox = "bwrap"` (the UI is in `/usr/local/share/hyperhq/web`, the default `web_dir`). The config is read at start: change it before step 6, or restart the units afterwards.
4. Copy the nftables rules of `pc-home` for `wb-test` (later `wb-home`), `systemctl reload nftables`.
5. `admin cli-install <version>` with the token in the environment (the probe must pass).
6. First admin and account as in `ops/README.md` "First start", but the company is `test`: `sudo -u hyperhq hyperhq --config /etc/hyperhq/hyperhq.toml admin company-add test --account main`, then `sudo systemctl enable --now hyperhq-front hyperhq-worker@test` and `sudo tailscale serve --bg --https=443 http://127.0.0.1:8470`.
7. Log in and store the token as company secret `CLAUDE_CODE_OAUTH_TOKEN` (Company → Secrets; it needs the front and worker running).
8. Acceptance checklist in `ops/README.md`, with `test` in place of `home` — every box ticked.

## 2. Test company (at least a week)

- Recreate two or three low-risk homelab agents in `test` (read-only jobs: reports, checks).
- Watch: `/health` in the uptime monitor, the inbox, costs against the budget, run protocols.
- Exercise once each: a question to a person, an approval, a stop, a worker restart during a run (`systemctl restart hyperhq-worker@test`: the run drains or is requeued, never failed), `sudo hyperhq admin update target/release/hyperhq` with a fresh build, `sudo hyperhq admin snapshot`.
- Anything odd goes into the HyperHQ repo as an issue before moving on.

## 3. Homelab company

1. `sudo sh ops/install.sh --company home` (creates `wb-home` and adds `hyperhq` to its group), then `sudo systemctl restart hyperhq-front` (the front reaches the new worker's socket only after a restart picks up that group), `sudo -u hyperhq hyperhq --config /etc/hyperhq/hyperhq.toml admin company-add home --account main`, `sudo systemctl enable --now hyperhq-worker@home` (until it runs, `/health` answers 503), nftables of `pc-home`. Set `global_tasks = 1` now (see 1.3) and `sudo systemctl restart hyperhq-worker@test hyperhq-worker@home`.
2. Rebuild each homelab agent from its Paperclip definition by hand (AGENT.md), with budgets and `may_*` rights no wider than in Paperclip. Secrets go in as company secrets; `GITHUB_TOKEN_NO_MERGE` for agents without `may_merge`.
3. Projects with their repositories or folders; routines (cron) re-entered and **left disabled**.
4. People: members, roles, team leads; notification channels per person.
5. Optional mirrors: Deck board and documents folder (`Company → Nextcloud Deck mirror`).

## 4. Parallel run (a few days)

- New work goes to HyperHQ; Paperclip finishes what it has. No routine runs in both.
- Daily: inbox empty or understood, no `run_failing`, costs plausible.

## 5. Switch

1. Enable the HyperHQ routines.
2. `systemctl stop paperclip-home` (unit name as installed) and `systemctl disable` it. Leave it installed.
3. Raise `global_tasks` back to 4 once Paperclip uses no runs, then `sudo systemctl restart hyperhq-worker@test hyperhq-worker@home` (the limit is read at start; running runs drain).
4. Note the date in the wiki.

## Going back

- Within the parallel run: disable the HyperHQ routines, `systemctl start paperclip-home`.
- After a bad HyperHQ update: `sudo hyperhq --config /etc/hyperhq/hyperhq.toml admin rollback` (binary), or `… admin rollback --restore /var/lib/hyperhq/admin-snapshots/before-update-<time>` if a migration ran (work since the snapshot is lost).
- Total failure: restore `vm-agents` from Proxmox Backup Server.
