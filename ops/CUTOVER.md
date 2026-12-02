# Cutover: the homelab moves from Paperclip to HyperHQ

Spec §19, with one change: HyperHQ runs on its own VM, `vm-hyperhq` (Debian 13), not next to Paperclip on `vm-agents`. Nothing is imported from Paperclip; agents are rebuilt by hand. Paperclip keeps running on `vm-agents` until the switch and stays installed afterwards. Every step on `vm-agents` needs the owner's go.

The instance runs one company, `home`. There is no separate test company: the first week runs low-risk agents in `home` itself.

## 0. Before anything

- [ ] `vm-hyperhq` is clean: the try-out instance of 2026-11-11 (company `test`) is gone. Either rebuild the VM from a fresh Debian 13, or remove the try-out: `sudo systemctl disable --now hyperhq-front hyperhq-worker@test`, then `sudo rm -rf /var/lib/hyperhq /etc/hyperhq /usr/local/share/hyperhq /usr/local/bin/hyperhq*` and `sudo userdel -r hq-test` (`install.sh` reuses the users `hyperhq` and `hyperhq-sock` if they exist).
- [ ] The first Claude credential is at hand: a `claude setup-token` token for HyperHQ's own login (not Paperclip's), or a Console API key. More can be added later under Admin → Claude access (`ops/README.md`, "Subscription login for agent runs").
- [ ] Proxmox Backup Server backs up `vm-hyperhq` (add it to the backup job), so a restore of the VM is possible.
- [ ] Release build of the commit to deploy, on Linux (see `ops/README.md` "Install"): `cargo build --release -p hyperhq`, `cd web && pnpm build`.

## 1. Install on vm-hyperhq

1. Host packages as in `ops/README.md` "Install" (bubblewrap, git, Node 22, sqlite3), then `sudo sh ops/install.sh --binary target/release/hyperhq --web web/dist` (stops before installing anything unless the sandbox check passes).
2. In `/etc/hyperhq/hyperhq.toml`: keep `[limits] global_tasks = 2` while Paperclip on `vm-agents` uses the same subscription (step 5 raises it); with an API key for HyperHQ the two do not share a limit. The config is read at start: change it before step 3, or restart the units afterwards.
3. `sudo hyperhq setup` with the company `home` (it creates `hq-home`, installs and probes the CLI with the token, creates your admin login and a first agent, and starts front and worker). It asks whether the token is a subscription token or an API key and stores it as the first entry under Admin → Claude access.
4. Egress rules: if `vm-hyperhq` filters outgoing traffic per user with nftables, give `hq-home` the rules `pc-home` has on `vm-agents`, then `systemctl reload nftables`.
5. `sudo tailscale serve --bg --https=443 http://127.0.0.1:8470`.
6. Notifications under **System** in the UI: the public URL `https://<vm-hyperhq>`, the Telegram bot token and the SMTP server (`ops/README.md`, "Notifications"). Leave `[notify]` out of `hyperhq.toml`, or it overrides the page.
7. An external uptime monitor watches `https://<vm-hyperhq>/health`.
8. Acceptance checklist in `ops/README.md` — every box ticked.

## 2. First week (at least a week)

- Create two or three low-risk homelab agents in `home` (read-only jobs: reports, checks).
- Watch: `/health` in the uptime monitor, the inbox, costs against the budget, run protocols.
- Exercise once each: a question to a person, an approval, a stop, a worker restart during a run (`systemctl restart hyperhq-worker@home`: the run drains or is requeued, never failed), `sudo hyperhq admin update target/release/hyperhq` with a fresh build, `sudo hyperhq admin snapshot`.
- Anything odd goes into the HyperHQ repo as an issue before moving on.

## 3. Homelab agents

1. Rebuild each homelab agent from its Paperclip definition by hand (AGENT.md), with budgets and `may_*` rights no wider than in Paperclip. Secrets go in as company secrets and are given to a department or agent (Admin → Integrations → Secrets & keys); `GITHUB_TOKEN_NO_MERGE` for agents without `may_merge`.
2. Projects with their repositories or folders; routines (cron) re-entered and **left disabled**.
3. People: members, roles, departments and their leads; notification channels per person.
4. Optional mirrors: Deck board and documents folder (`Admin → Nextcloud mirror`).

## 4. Parallel run (a few days)

- New work goes to HyperHQ; Paperclip finishes what it has. No routine runs in both.
- Daily: inbox empty or understood, no `run_failing`, costs plausible.

## 5. Switch

1. Proxmox Backup Server has a fresh backup of `vm-agents`.
2. Enable the HyperHQ routines.
3. On `vm-agents`: `systemctl stop paperclip-home` (unit name as installed) and `systemctl disable` it. Leave it installed.
4. If step 1.2 kept `global_tasks` low for the shared subscription, raise it to what `vm-hyperhq` and the subscription carry, then `sudo systemctl restart hyperhq-worker@home` (the limit is read at start; running runs drain).
5. Note the date in the wiki.

## Going back

- Within the parallel run: disable the HyperHQ routines, `systemctl start paperclip-home` on `vm-agents`.
- After a bad HyperHQ update: `sudo hyperhq --config /etc/hyperhq/hyperhq.toml admin rollback` (binary), or `… admin rollback --restore /var/lib/hyperhq/admin-snapshots/before-update-<time>` if a migration ran (work since the snapshot is lost).
- Total failure of HyperHQ: restore `vm-hyperhq` from Proxmox Backup Server, or go back to Paperclip as above.
