# Claude CLI updates from the UI — design

Status: approved and implemented, 2026-11-10. Branch `feat/cli-updates`.

## Why

Agents name models by alias (`opus`, `sonnet`). A new model needs a newer `claude` CLI, not a new
HyperHQ build. Today an instance admin has to notice a release and run
`sudo -u hyperhq env CLAUDE_CODE_OAUTH_TOKEN=… hyperhq … admin cli-install <version>` by hand.
The owner wants to be told when a new version exists and install it with one click, keeping the
existing safety net: probe before activate, previous version kept for rollback.

## Goals

- The front checks once a day for the newest `@anthropic-ai/claude-code` version.
- A new version shows up in a new, instance-wide **System inbox** (not the company inboxes), and
  each instance admin gets one notification per version on their own channels.
- One click installs it: the existing `cli::install` (install into staging → probe → activate).
- One click rolls back to the previous version.
- The probe has a credential of its own at instance level, entered once.

## Non-goals

- No automatic installs, ever. Every install is a click by an instance admin.
- No per-company update UI (the existing `admin cli-pin` stays a command).
- No changelog parsing; the notice links to the upstream changelog.
- No other system notice kinds yet. The table is general so later ones (failed snapshot, expiring
  token) fit, but only CLI notices are built now.

## Anti-goals

- A version that failed its probe must never become active (unchanged from today).
- The front must never read company secrets (`InaccessiblePaths=/var/lib/hyperhq/companies`).
- The probe token is never returned by any API, only "set / not set" and when it was set.

## Constraints

- The front runs as `hyperhq` under systemd with `ProtectHome=yes`, `ProtectSystem=strict`,
  `ReadWritePaths=/var/lib/hyperhq /run/hyperhq`. So npm and the CLI get `HOME` and the npm cache
  inside `data_dir` (e.g. `data_dir/cli-home`, `npm_config_cache=data_dir/cli-home/.npm`); nothing
  under `/home` or `/tmp` may be needed across runs.
- An install takes minutes (npm + up to 180 s probe): it runs as a background job in the front,
  one at a time; the UI polls its state.
- Only instance admins (`users.instance_admin`) see and use any of this.
- Existing CLI path keeps working: `admin cli-install` uses the stored probe token when the
  environment has none.

## Design

### Version check

- New config key `cli_latest` (shell command, like `cli_installer`), default
  `npm view @anthropic-ai/claude-code version`. Empty string turns checks off. Tests use `echo 9.9.9`.
- The front runs it at start and every 24 h, plus on "Check now". Output is trimmed and must pass
  the existing `valid_version`.
- Result (latest version, checked time, last error) is kept in memory; only notices persist.
- If the latest version is newer than the active one and is not already `active`, `previous` or
  `failed`, a notice `cli_update:<version>` is created (unique key, so no duplicates) and older
  open `cli_update:*` notices are resolved. Version comparison: numeric per dot-separated part.
- No managed version active (fresh instance, or `claude_bin` pointing at a foreign install): no
  notice and no notification. The System view still shows the latest version with Install, so
  the first install can also happen from the UI. *(Builder's call.)*

### System notices

- Instance migration `007_system_notices.sql`: `system_notices(id, key UNIQUE, kind, title, body,
  created_ms, resolved_ms, resolved_by)`.
- A notice is resolved by "Dismiss", by a successful install of that version, or by a newer one.
- On creation, each instance admin gets one message on their enabled channels (reuse
  `notify::channels_of` + `Notifier::send`; `Message.company` empty, link `#/system`).

### Probe token

- Stored in `data_dir/cli-probe.token`, mode 0600, owner `hyperhq` (like `vapid.key`).
- Set from the UI (System → Claude CLI, write-only field) or with `admin cli-token-set` (reads
  stdin). Follow-up once PR #8 (`hyperhq setup`) is on `main`: the wizard stores the token it
  already asks for as the probe token too.
- The probe passes it as `CLAUDE_CODE_OAUTH_TOKEN`, or as `ANTHROPIC_API_KEY` when it starts with
  `sk-ant-api`.
- No token set → Install answers "set a probe token first" and the System view says so.

### Install, rollback

- The front runs with `UMask=0007`, but workers (`hq-<slug>`, not in group `hyperhq`) must read
  and execute the installed CLI. So `cli::install` runs `chmod -R u=rwX,go=rX` on the staging dir
  before the rename (as `install.sh` does for the web UI) and keeps `data_dir/cli` at 0755. The
  CLI holds no secrets; this matches the permissions a manual `sudo -u hyperhq` install gets
  today. *(Builder's call.)*
- `cli::install` and `cli::rollback` get an `actor` for the audit row (`user:<id>` from the UI,
  `system:admin-cli` from the command).
- The front holds one install job at a time: `{version, state: running|ok|failed, error, started}`.
  A second Install while one runs answers 409.
- After a successful install the matching notice is resolved and a resolved "installed by" line
  stays in the list. A failed install leaves the notice open; the version shows as `failed` with
  its probe error.

### API (front, instance admins only)

- `GET /api/system` → `{notices, cli: {versions, latest, checked_ms, check_error, token_set_ms, job}}`
- `POST /api/system/cli/check`
- `POST /api/system/cli/install {version}`
- `POST /api/system/cli/rollback`
- `PUT /api/system/cli/token {token}`
- `POST /api/system/notices/{id}/dismiss`

### UI

- New nav pane "instance" with "System" (shortcut 9) and a count of open notices, only for
  instance admins. Route `#/system`.
- System view, one column, in the style of the existing views (`Pane`, `Button` from `common.tsx`):
  1. Notices pane: list of open notices (tag + title + time), resolved ones greyed below. The
     selected notice shows its text, the active version, a changelog link
     (`https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md`) and Install / Dismiss.
  2. "claude cli" pane: "checked <time>" + Check now; one row per version: `active` (green),
     `previous` with Roll back, `failed` with its probe error; the latest version with Install
     when it is not installed yet; the running job with a spinner text.
  3. Probe token: password field + Save; shows "set on <date>" or "not set — Install needs it".
  The owner approved this layout as a mockup in the brainstorming session.

## Risks

- npm needs outbound HTTPS from the front (`hyperhq` user). Today there are no egress rules for
  it on vm-hyperhq; if they come, they must allow the npm registry.
- PR #8 (`feat/onboarding`) also touches `cli.rs` and `main.rs`: expect merge conflicts, rebase
  whichever lands second.

## Left to the builder

- Exact file layout (e.g. a `system.rs` module next to `notify.rs`), component split, styling via
  existing CSS variables and `common.tsx` parts.
- Polling interval for the job state while an install runs.
