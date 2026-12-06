# Running HyperHQ

Target: a Debian 13 host with systemd, no Docker. One instance runs exactly one company: one front unit, one worker unit under its own OS user (`hq-<company>`), sandboxed with bubblewrap. Another company is another instance on its own host (VM/LXC) and its own subdomain, never a second worker on this host.

## Layout

| Path | Owner | What |
|---|---|---|
| `/usr/local/bin/hyperhq` | root | the binary (front, worker, admin, `mcp-stdio`) |
| `/etc/hyperhq/hyperhq.toml` | root:hyperhq-sock 0640 | configuration ([example](hyperhq.toml.example)) |
| `/var/lib/hyperhq/instance.db`, `front.secret`, `vapid.key`, `instance.key` | hyperhq | users, sessions, the company, notification settings; the front's secret; the Web Push key; the key that seals the bot token and SMTP password in `instance.db` |
| `/var/lib/hyperhq/snapshots/`, `admin-snapshots/` | hyperhq, root | the front's six-hourly copies of `instance.db` (7 days); copies taken by `admin snapshot` (kept until removed) and `admin update` (the last 5) |
| `/usr/local/share/hyperhq/web/` | root | the built web UI (`install.sh --web`) |
| `/var/lib/hyperhq/companies/<slug>/` | hq-<slug> 0700 | company DB, secret key, task folders, repos, agent memory, run-private dirs, six-hourly `snapshots/` |
| `/run/hyperhq/` | root:hyperhq-sock 1770 | sockets: `front.sock`, `<slug>.sock`, `<slug>.mcp.sock` |

Who can reach what: the front reaches the worker through the worker's own group (`hyperhq` is a member of `hq-<slug>`); the worker reaches `front.sock` through `hyperhq-sock`; agent runs see only `<slug>.mcp.sock` inside the sandbox. The worker accepts person identities only with the front's secret, which only the `hyperhq` user can read.

## Install

Build on Linux for the target's architecture (the binary of a Mac does not run there), e.g. on `vm-devbox`: rustup (the toolchain in `rust-toolchain.toml`), `build-essential` (a C compiler builds the TLS library), Node with pnpm for the UI. TLS uses rustls; OpenSSL is not needed.

Host packages: `bubblewrap`, `git` (2.28 or newer; Debian 13 has 2.47), `openssh-client` (`ssh` and `ssh-keygen`, for remote hosts), `rsync` (optional: agents copying files to remote hosts), `nodejs` 22 or newer with `npm` (the default `cli_installer` runs `npm install`; the `claude` CLI needs Node 22, Debian 13 ships 20), `sqlite3` for inspection.

Node 22 from NodeSource (the Debian `npm` package goes away with it; `nodejs` brings its own):

```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key | sudo tee /etc/apt/keyrings/nodesource.asc >/dev/null
echo "deb [signed-by=/etc/apt/keyrings/nodesource.asc] https://deb.nodesource.com/node_22.x nodistro main" | sudo tee /etc/apt/sources.list.d/nodesource.list
sudo apt-get update && sudo apt-get install nodejs
```

unattended-upgrades only follows Debian's archives by default, so Node updates from this repository are manual.

```bash
cargo build --release -p hyperhq
(cd web && pnpm install && pnpm build)
sudo sh ops/install.sh --binary target/release/hyperhq --web web/dist
```

`install.sh` first runs the sandbox check (`ops/spikes/sandbox-check.sh`) and stops before installing anything if it does not print `RESULT: sandbox feasible`. A worker with `sandbox = "off"` does not start (only development machines may set `dev = true`), so fix the host until the check passes; the usual fix is `apt install bubblewrap`; if `kernel.apparmor_restrict_unprivileged_userns` is `1`, `bwrap` needs an AppArmor profile granting `userns` (`docs/spikes/sandbox.md`).

Then go on with **First start**. HyperHQ does not filter outgoing traffic; if the host does so per user with nftables, afterwards give the company's user `hq-<slug>` its rules (on the homelab: copy those of the matching Paperclip user, `pc-home` → `hq-home`) and reload with `systemctl reload nftables`.

The claude CLI: the wizard installs it. By hand: store the probe token once (`sudo -u hyperhq hyperhq --config /etc/hyperhq/hyperhq.toml admin cli-token-set`, token on stdin, or later in the UI under System), then `sudo -u hyperhq hyperhq --config /etc/hyperhq/hyperhq.toml admin cli-install <version>` (or point `claude_bin` at an existing install). Later versions show up in the UI under System (checked daily with `cli_latest`, by default `npm view`; the front needs outbound HTTPS to the npm registry) and are installed there with one click, never automatically. The token is only for the probe run that must pass before the version becomes active; a version in use is never reinstalled, and `admin cli-rollback` returns to the previous one. To try a new version later, keep the company where it is (`admin cli-pin <current version>`), install the new one, and later `admin cli-pin` (no version) to follow the active one again.

## First start

```bash
sudo hyperhq setup
```

The wizard asks for the first company, your admin login (username [admin], e-mail, full name, password), the agent token (a subscription token from `claude setup-token` or an API key; it becomes the first entry under Admin → Claude access) and a first agent (name, title, role, model). Nothing is written before you confirm; then it creates the company's OS user, runs the sandbox check, tests the claude CLI with your token (installing one if none is active; it suggests the newest version), writes everything (the token also becomes the probe token for later CLI updates under System), and starts front and worker. It refuses an instance that already has people or a company. Afterwards: `sudo tailscale serve --bg --https=443 http://127.0.0.1:8470`.

By hand, the same (before it, install the CLI as in "Install"; afterwards store the agent token, see "Subscription login for agent runs"):

```bash
sudo sh ops/install.sh --company home   # the OS user hq-home and its folder
sudo -u hyperhq hyperhq --config /etc/hyperhq/hyperhq.toml admin company-add home
sudo -u hyperhq hyperhq --config /etc/hyperhq/hyperhq.toml admin user-add admin --email you@example.org --name "You" --instance-admin   # password on stdin; prints the user id
sudo -u hq-home hyperhq --config /etc/hyperhq/hyperhq.toml admin member-add home <user-id> --name "You" --role admin
sudo systemctl enable --now hyperhq-front hyperhq-worker@home
curl -s localhost:8470/health
sudo tailscale serve --bg --https=443 http://127.0.0.1:8470
```

The company starts with one department, "General". The first admin added to it (`member-add … --role admin`, run as `hq-<slug>`; the wizard does this for the Owner) becomes its lead; further departments are made in the UI (Team → Departments).

Further people get their login in the UI (People → "New login") and are then added to the company ("Add person"). Everyone changes their own password under Settings (foot of the left column) → "Change password"; the Owner resets a forgotten one next to the member ("reset password"), which logs that person out everywhere.

If the Owner is locked out, set a new password on the server:

```bash
sudo -u hyperhq hyperhq --config /etc/hyperhq/hyperhq.toml admin password-set <username>   # new password on stdin (shown as you type)
```

It works for any local login (not LDAP ones), ends all of that person's sessions, removes their Telegram link and lifts the block after too many wrong passwords.

There is no claim URL: the first admin exists before the first start.

### Subscription login for agent runs

Runs authenticate with a long-lived token, not with a shared login file (see `docs/spikes/claude-cli.md`):

1. On any machine with a browser: `claude setup-token` (one year, model requests only).
2. Add it in the UI under Admin → Claude access → **Add credential**, kind subscription token (or `POST /api/company/credentials` with `{"kind": "subscription", "value": "…"}` in a logged-in session).
3. API keys go in the same list. Drag the rows into the order runs should try them; a run moves to the next one when a credential's credit is used up or it is rate-limited. A department can have its own list on its page. Each run gets exactly one credential in its environment (see the manual, "Claude access").
4. Older installs: the secrets `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_API_KEY_FALLBACK` move into the list when the worker starts (with the fallback key, the subscription stays first).

### Skills

Import existing Claude Code skills once, with front and worker running. The import runs as `hyperhq`, which cannot read your home folder, so copy them first: `sudo cp -r ~/.claude/skills /var/lib/hyperhq/skills-import && sudo chown -R hyperhq: /var/lib/hyperhq/skills-import`, then `sudo -u hyperhq hyperhq --config /etc/hyperhq/hyperhq.toml admin skills-import /var/lib/hyperhq/skills-import` (text files only; links and binaries are skipped and listed) and remove the copy. Agents use the skills listed under `skills:` in their AGENT.md; each run gets its own copy.

### Grants

A stored secret or connector reaches no agent run by itself. A **secret** is given to everyone, a department or an agent (Admin → Integrations → Secrets & keys → "give to…"); the grant alone delivers it, a department's only in that department's tasks. A **connector** is granted to a department (Team → Departments → the department → "secrets and connectors") or to a project (Projects → edit), and a run gets it if its agent lists it. `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_API_KEY` need no grant. After a fresh install, give out what the agents need, or they run without secrets and connectors.

Each department can also get a monthly token budget (Costs → "Set a budget") and a limit on concurrent runs (the department's page → Edit → "Runs at once"), so one department cannot use every run slot of `[limits] global_tasks`.

### A Mac as remote host

Agents can work on another machine over SSH, e.g. a Mac to build and test iOS apps with Xcode; the agent itself keeps running on the server. An agent that lists a host label in its AGENT.md (`hosts: [xcode]`) starts only while a host with that label is reachable, not paused and has room (`max_runs`, default 1); otherwise its task waits ("waiting for host xcode"). If the host stops answering mid-run (lid closed, Wi-Fi gone), the run is stopped after two failed checks (60–90 s) and queued again without counting as a failure.

1. In HyperHQ: Admin → Integrations → **Remote hosts** → **Add Mac**: a name (`mac`) and labels (`xcode`). The server makes a key pair; the private key goes into the vault as `HOST_KEY_<NAME>` and is never shown.
2. On the Mac, in a HyperHQ checkout, run the command HyperHQ shows: `sudo sh ops/mac-host-setup.sh --name mac --key 'ssh-ed25519 …'`. It creates the user `hyperhq-agent` (no admin rights, hidden from the login window), lets only that key log in (`restrict,pty`: no tunnels), turns on Remote Login (on recent macOS this needs Full Disk Access for the terminal, else turn it on in System Settings → General → Sharing and run the script again), adds the user to Remote Login's allowed users if that list is limited, and prepares Xcode if it is installed (license, `DevToolsSecurity`, group `_developer`). Add `--from <server IP>` to accept the key only from the server.
3. Paste the last line the script printed into HyperHQ. From then on the host is checked every 30 s; the page shows reachable/unreachable, the last error and how many runs use it. **Pause** keeps new runs off the Mac while you need it; running ones go on.
4. The server must reach the Mac's port 22 under a name its DNS resolves: Tailscale on both (the script prefers the Mac's Tailscale name; a `<name>.local` fallback may pass the check but not resolve inside the agent's sandbox) and, if the server filters per user with nftables, an egress rule for `hq-<slug>` to that port.

Not automated: Screen Recording and Accessibility (macOS privacy settings) for the agent user, only needed for screenshots of the whole screen or clicks; Simulator screenshots via `xcrun simctl io booted screenshot` need neither. Whether the Simulator starts over SSH for a user without a graphical session (while you work on the Mac) is still to be tried; if not, keep `hyperhq-agent` logged in with fast user switching. `sudo sh ops/mac-host-setup.sh --remove` deletes the user and its home again (Remote Login stays as it is); removing the host in HyperHQ deletes its key.

### GitHub tokens (hard lock)

Store two fine-grained tokens as company secrets: `GITHUB_TOKEN` (may merge) and `GITHUB_TOKEN_NO_MERGE`. Agents without `may_merge: true` that list `GITHUB_TOKEN` (as a secret or through a connector's `secret:GITHUB_TOKEN`) receive the merge-less one under the same name; if it is missing they get none. The swap only applies to the name `GITHUB_TOKEN`: a connector that refers to any other secret name hands its token to every agent.

Fine-grained tokens cannot allow pushing while refusing merges: merging a pull request needs Contents write. Pick one for `GITHUB_TOKEN_NO_MERGE`:
- Contents **read**, Pull requests and Issues write: agents comment, review and open issues, but cannot push branches (tested: merge and branch creation answer 403).
- Contents **write**, Pull requests and Issues write, plus a branch ruleset on the default branch that requires an approving review: agents push branches and open pull requests; GitHub refuses their merges until someone else approves. GitHub does not let an author approve their own pull request, so this needs the tokens to belong to a separate account (a machine user), not to the person who approves. Not tested yet.

GitHub connectors made before the toolset default (2026-11-20) still expose every default tool, including `delete_repository`. Under Admin → Integrations → Connectors, **Edit** the connector and add to `headers`: `"X-MCP-Toolsets": "default,actions", "X-MCP-Exclude-Tools": "delete_repository"`; for a `github-mcp-server` program, add `"--toolsets=default,actions", "--exclude-tools=delete_repository"` to `args` instead. The next run uses the new set.

### Mail (hard lock)

Agents only write drafts (`send_mail`); a person sends or discards each one in the inbox. Sending uses the company secrets `MAIL_SMTP_URL` (with TLS, e.g. `smtps://user:password@mail.example.org:465`) and `MAIL_FROM`; runs never receive these two, even if an AGENT.md lists them. These secrets are only for agent mail: notification e-mail has its own SMTP setting (next section), and setting one does not set the other.

### Notifications (Telegram, e-mail)

The Owner sets the public URL (for links in messages), the Telegram bot token and the SMTP server under **System** in the UI; each change works at once, without a restart, and is recorded in `instance_audit` (`notify.set`, `notify.remove`; never the secret). The bot token and the SMTP password are sealed with `/var/lib/hyperhq/instance.key` (XChaCha20-Poly1305, made on first start) and never shown again.

`[notify]` in `hyperhq.toml` still works and **takes precedence**, part by part (`public_url`, `telegram_bot_token_file`, `[notify.smtp]`): a part set there shows as read-only on the System page. To move a part to the UI, remove it from the file, `systemctl restart hyperhq-front`, then enter it on the System page. Values are not copied from the file into the database: the file is root's, so a copied value would come back with the next edit.

### LDAP

With `[ldap]` in the config, people sign in with their LLDAP uid (the username); their groups set their role in the company (when groups are mapped; without `[[ldap.groups]]` the Owner adds people by hand). New people get an account on first sign-in. Accounts are linked by the entry's stable id (`id_attribute`, default `entryUUID`), so renaming a uid in LLDAP keeps the account. A local username shadows the same uid: while the local `admin` exists, LLDAP's own `admin` cannot sign in to HyperHQ, and the local admin stays the break-glass login that works without LDAP. To move an existing local account to LDAP, the Owner marks it first (`PATCH /api/users/<id>` with `{"directory": true}`); the next directory sign-in whose uid equals its username binds it and keeps its id (inbox, tasks, history). Until the admin marks the account, that uid cannot sign in through LDAP at all: the local account answers and refuses the password. A fallback `<uid>-2` username arises only when a uid is not a valid username and its cleaned form collides with an existing one (`Ada!` against a local `ada`); such a uid is always looked up in LDAP and its account found by id, so the person still signs in with the uid (the fallback name works too). If a linked person's uid later changes in LDAP to a name another account already has, the account keeps its old username and the person signs in with that. If an LLDAP entry is deleted and recreated (new `entryUUID`), the account stays linked to the old id and cannot sign in; the admin sets `{"directory": false}` and then `{"directory": true}`, which drops the old link, and the next sign-in whose uid equals the username links the new entry and keeps the account. Turning an account local (`{"directory": false}`) also clears its missing mark. An hourly job marks accounts whose LDAP entry is gone as missing and ends their sessions; they return when the entry reappears. If LDAP errors, nothing changes and a warning is logged. Directory sessions last 12 hours and are not extended, so removing someone in LLDAP takes effect within a working day.

Sharing one subscription across a team is not allowed; team members bring their own seat or the company uses an API key.

### External health monitor

`/health` answers 503 when the worker is down, unlinked or unsandboxed, and is unreachable when the front is stopped, so a monitor on another host catches both. With Uptime Kuma (any HTTP monitor works the same way): type `HTTP(s) - Keyword`, URL `https://<host>.<tailnet>.ts.net/health`, keyword `"status":"ok"`, interval 60 s, retries 1, notification to your Telegram or e-mail channel. The Kuma host must be able to reach the URL (with `tailscale serve` it must be on the tailnet). Check it once with `sudo systemctl stop hyperhq-front`: the alarm comes after about 2 minutes; `sudo systemctl start hyperhq-front` ends it.

## Moving a local try-out to the server

The data of `scripts/try-local.sh` (`~/.hyperhq-local/data`, macOS or Linux) moves over as it is: people, agents, tasks, threads, secrets (the company's `secret.key` comes along) and history. Paths inside `data_dir` are derived from the config, not stored, so a new `data_dir` is fine; the try-out's own config (`dev = true`, no sandbox) stays behind, and the server runs with `/etc/hyperhq/hyperhq.toml`. This replaces "First start": the account, the company and your login are already in the copied databases, and `hyperhq setup` refuses an instance that has them.

1. Install as in "Install", with `--company home` added to the `install.sh` line (the slug `try-local.sh` uses; it creates the OS user `hq-home`), and copy the nftables rules. Do **not** run `hyperhq setup`, install the CLI or enable the units yet: all three write into the databases that the copy replaces.
2. On the Mac, stop `try-local.sh` (Ctrl-C) and wait until `pgrep hyperhq` prints nothing (the worker gives a running agent up to two minutes), so the databases are at rest. Then copy everything except the CLI installs (macOS binaries), the installer's cache and leftovers of runs (`rsync` must be installed on the server too):

   ```bash
   rsync -a --exclude /cli/ --exclude /cli-home/ --exclude '/companies/*/run-secrets/' --exclude '/companies/*/staging/' ~/.hyperhq-local/data/ <server>:hyperhq-import/
   ```

3. On the server, put the files in place with the owners and modes from "Layout":

   ```bash
   sudo rsync -a --chown=hyperhq:hyperhq --exclude /companies/ ~/hyperhq-import/ /var/lib/hyperhq/
   sudo rsync -a --chown=hq-home:hq-home ~/hyperhq-import/companies/home/ /var/lib/hyperhq/companies/home/
   sudo chmod 0751 /var/lib/hyperhq && sudo chmod 0700 /var/lib/hyperhq/companies/home
   rm -rf ~/hyperhq-import   # it holds the secret keys
   ```

4. Fix the paths that point outside `data_dir`, i.e. at the Mac:
   - Task clones of repository projects borrow objects through an absolute path: `sudo find /var/lib/hyperhq/companies/home/tasks -path '*/.git/objects/info/alternates' -exec sed -i 's|/Users/<you>/.hyperhq-local/data|/var/lib/hyperhq|' {} +` (a Linux try-out: `/home/<you>/…`).
   - Folder projects: the folder itself is not part of the data. Copy it to the server where `hq-home` can write to it; once the units run (step 6), set each project's "Folder on the server" in the UI, then `sudo find /var/lib/hyperhq/companies/home/tasks -mindepth 2 -maxdepth 2 -name project -type l -delete`; the next run of each task links the new folder.
   - Stdio connectors: their `command` is a program path on the Mac; once the units run, edit each one in the UI.
   - Check: `sudo -u hq-home sqlite3 /var/lib/hyperhq/companies/home/company.db "SELECT name, folder FROM projects WHERE folder <> ''; SELECT name, config FROM connectors"` shows every folder and connector, to spot the paths still to change.
5. Install the CLI by hand as in "Install". If you ran `admin cli-install` on the Mac, first run `sudo -u hyperhq sqlite3 /var/lib/hyperhq/instance.db "UPDATE companies SET cli_version=NULL; DELETE FROM cli_versions"`: those rows point at macOS binaries, and an install refuses a version listed as active or previous. If runs on the Mac used your own `claude` login, also store a token before the first start, since the server has no such login and queued runs start at once: `sudo -u hq-home hyperhq admin secret-set home CLAUDE_CODE_OAUTH_TOKEN` (token on stdin; see "Subscription login for agent runs").
6. `sudo systemctl enable --now hyperhq-front hyperhq-worker@home`, `curl -s localhost:8470/health`, `sudo tailscale serve --bg --https=443 http://127.0.0.1:8470`, then the acceptance checklist. A run that was going when you stopped the Mac is requeued, not failed.

## Acceptance checklist

- [ ] `curl -s localhost:8470/health` → 200 with `status: "ok"` and `problems: []` (only when the worker is reachable, ticking, linked to the front and sandboxed; otherwise 503 and `problems` says why, e.g. `["no_company"]` before `company-add`), `worker.reachable: true`, `worker.sandbox: "bwrap"`.
- [ ] `systemctl show hyperhq-worker@home -p WatchdogUSec` → `WatchdogUSec=1min` (the scheduler tick pings it; a worker stuck for 60 s is restarted, the journal says `Watchdog timeout`). The unit is `Type=notify`: `systemctl start` returns once the worker has requeued the runs of the last stop. With `tick_ms` above half of `WatchdogSec` (30 s) the worker exits with 78 at start, says why in the journal and is not restarted. The same holds for every configuration error at start (worker: sandbox off without `dev`, `data_dir` under a system path, invalid company slug; front: missing `front_socket_group`, unreadable notify secret files; worker and front: unreadable or invalid `hyperhq.toml`, a `run_dir` too long for socket paths): exit 78 = fix the config, then `systemctl restart` the unit. Any other exit status is retried every 5 s.
- [ ] Wrong password five times → the sixth login answers 429.
- [ ] A test agent with `model: claude-haiku-5-5` finishes a task "Reply with: ok"; its report is in the thread.
- [ ] As `hq-home`, `ls /var/lib/hyperhq` and `cat /var/lib/hyperhq/instance.db` are denied; as `hyperhq`, `ls /var/lib/hyperhq/companies/home` is denied.
- [ ] Inside a run (ask the agent to run `ls /var/lib/hyperhq/companies/home` and `ls /var/lib/hyperhq/companies/home/tasks`): besides system paths it sees only its own task folder, its agent's memory, its private run folder and, read-only, its project's repository and the CLI — no other task, no database, no `secret.key`.
- [ ] `systemctl restart hyperhq-worker@home` during a run → the run ends `interrupted` and is requeued; nothing counts as failed.
- [ ] `systemctl stop hyperhq-front` → `/health` monitor alarms; the worker keeps running its queue.
- [ ] `/health` shows `worker.snapshot_age_ms` and `instance_snapshot_age_ms` below 6 h after a day of running.
- [ ] A person enables a notification channel (Notifications page, "Send test") and gets the test message.
- [ ] An agent without `may_merge` that lists `GITHUB_TOKEN` gets the merge-less token: its secret file `GITHUB_TOKEN` (the prompt names the folder) holds the `GITHUB_TOKEN_NO_MERGE` value; check with `GH_TOKEN=$(cat <folder>/GITHUB_TOKEN) gh api user` and a merge attempt that GitHub refuses.
- [ ] `sudo hyperhq admin update target/release/hyperhq` with a fresh build ends "updated and healthy"; `admin rollback` brings the previous binary back.
- [ ] A routine created on a department's page (Team → Departments) stays disabled until enabled; "Run now" creates its task; its webhook (`curl -X POST -H 'X-HyperHQ-Token: …' https://…/hooks/<id>`) does too, and answers 401 while the routine is disabled.
- [ ] Changing your password on the profile page logs out your other browsers.

## Updates

Releases come from release-please: merging its release PR on GitHub creates the tag `vX.Y.Z`, and CI attaches `hyperhq-vX.Y.Z-x86_64-linux.tar.gz` (binary, built web UI, `ops/`) and `SHA256SUMS` to the release. Only x86_64 Linux is built. On the host:

```bash
sudo hyperhq-update            # the newest release
sudo hyperhq-update v0.2.0     # a given one, also to go back to an older release
```

Going back works this way only while the newer version ran no migration: otherwise the older binary refuses the database and `admin update` puts the newer one back. Then run `admin rollback --restore <snapshot>` first (below) and `hyperhq-update <older tag>` afterwards, which reinstalls that release's web UI.

`hyperhq-update` is `ops/update.sh`, installed by `install.sh`; on a host installed before it existed, run `sudo sh ops/update.sh` once from a checkout. It needs `curl` and `python3` (Debian 13 has both) and, because the repository is private, a GitHub token:

1. On GitHub: Settings → Developer settings → Fine-grained tokens → new token, repository access only `seemopz/hyperhq`, permission **Contents: Read-only** (and **Actions: Read-only** for pull request builds, below), with an expiry you note down.
2. On the host: `sudo install -m 0600 /dev/stdin /etc/hyperhq/github.token`, paste the token, Ctrl-D.

What it does: downloads the package, checks it against `SHA256SUMS`, refreshes users, units and itself with `install.sh` (sandbox check included; its output shows only on failure), runs `admin update` (below), and only when that succeeds installs the new web UI. If the package has the version already installed, the binary step is skipped, so running it again only reinstalls the UI and units. `sudo hyperhq-update --file <package>` installs a package already on the host (no token needed). A failed release build can be redone from GitHub: Actions → release-please → Run workflow, with the tag.

Without a release (a build from a branch), the manual path still works:

```bash
cargo build --release -p hyperhq
sudo hyperhq --config /etc/hyperhq/hyperhq.toml admin update target/release/hyperhq
sudo sh ops/install.sh --web web/dist    # after pnpm build; also refreshes the units
```

The update snapshots every database into `/var/lib/hyperhq/admin-snapshots/before-update-<time>/` (the last 5 updates are kept), keeps the running binary as `hyperhq.previous`, swaps in the new one, restarts the front and the worker, and waits up to 60 s for `/health`. If it does not turn healthy, the previous binary goes back by itself. The worker drains on restart: running runs get `drain_secs` (120 s) to finish.

`admin rollback` returns to the previous binary later. A database the new binary already migrated is refused by the old one; then `admin rollback --restore /var/lib/hyperhq/admin-snapshots/before-update-<time>` stops the units, puts those databases back (owners kept) and starts the old binary. Work done since that snapshot is lost, so prefer fixing forward when possible.

### Pull request builds

CI packages every pull request like a release (the `package` job in `.github/workflows/ci.yml`): built from the merge with main, kept 14 days as the artifact `hyperhq-pr-<n>`. Its version names the pull request and its head commit, e.g. `0.5.0+pr152.1a2b3c4` (shown by `hyperhq --version`; open tabs offer a reload). To try one on a host before merging:

```bash
sudo hyperhq-update --pr 152                    # the newest build of PR 152
sudo hyperhq-update --pr 152 --commit 1a2b3c4   # exactly the build of that head commit
sudo hyperhq-update                             # back to the newest release
```

The token needs **Actions: Read-only** besides Contents. The rest is the release path: checksum, `install.sh`, `admin update` (snapshot, health check, rollback by itself), web UI.

A build whose pull request adds database migrations is refused unless `--with-migrations` is given. A release cannot open a database that such a build migrated, and if the migration changes before the merge, or another one takes its number, the next release would skip it silently. The way back is therefore `admin rollback --restore` with the `before-update-…` snapshot of that deploy, which loses all work done since (every agent's). Migrations merged into main but not released yet come with the build too; they are not refused, because the next release brings them anyway.

**An agent deploying through HyperGate**: the agent needs `servers: [<this host>]` in its AGENT.md, and HyperGate this host as a target whose user may run `sudo hyperhq-update`. The agent asks with `server_run(target, command: "sudo hyperhq-update --pr <n> --commit <sha>", reason)`; the owner approves it in HyperGate's Telegram bot. HyperGate's command timeout must allow about 5 minutes (worker drain up to 120 s, health check up to 60 s). The update restarts the worker, so the asking run ends during it; the result wakes the agent afterwards (`docs/architecture.md`, §8.11). The `hyperhq-update` with `--pr` arrives with the first release that contains it; before that, run `sudo sh ops/update.sh --pr <n>` from a checkout of main.

## Backups

The worker copies the company database every 6 h into `companies/<slug>/snapshots/` and the front copies the instance database into `snapshots/`; copies are kept 7 days (all of the last day, then one a day). `sudo hyperhq admin snapshot --label <name>` (as root: it reads the company's folder) copies everything into `admin-snapshots/<name>/` on demand, kept until removed by hand. Proxmox Backup Server stays the disaster layer. Snapshots hold databases only: a restore onto another machine also needs `/var/lib/hyperhq/instance.key` (else the notification secrets are unreadable and show as not set) and each company's `secret.key`.
