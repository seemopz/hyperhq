# Tool proxies: strong credentials stay in HyperHQ, rules apply per call

Date: 2026-12-15 · Status: draft, not decided (open questions at the end)

## Intent

An admin adds one strong credential (for example a GitHub token that can do everything). Agents
never see it. They reach the service through HyperHQ, and HyperHQ decides per call: allowed, ask a
person first, or refused. The same core serves more services later; GitHub comes first.

## Why: what holds today and what does not

- A granted `GITHUB_TOKEN` is a file in the run's private dir (`secrets::materialize`) and a
  resolved `Bearer` value in `mcp.json`. Whatever the token can do, the agent can do, with `curl`
  if need be.
- The only hard limit is the token itself: without `may_merge` the run gets the twin
  `GITHUB_TOKEN_NO_MERGE` (`secrets::locked_name`, `MERGE_SECRETS`). Every further limit would need
  another twin token, and many limits cannot be expressed as token scopes at all (push a branch but
  not `main`).
- `may_push`, `may_push_protected` and `may_merge` also become `deny` rules in the run's
  `settings.json` (`agents::permission_rules`), but those match command text (`Bash(git push *)`).
  They depend on the CLI and are bypassed by another spelling (`git -c x=y push`, `curl` against
  the API).
- There is no "ask first" for a single API action, no record of what an agent did with a token, and
  taking access away means rotating the token for everyone.
- The dropped TODO "per-tool connector permissions" would cover MCP tools through `settings.json`
  rules, but with the same weakness: the token is still in the sandbox.

## Approaches

1. **More scoped tokens** (status quo extended): one fine-grained token or twin per limit. Cheap,
   but coarse, and each new limit is a new secret for the admin to make and rotate.
2. **GitHub App, a short-lived installation token per run**, limited to the project's repository
   and chosen permissions. Better than personal tokens (expires within an hour, per repo), but
   still in the sandbox, GitHub only, cannot tell "push a branch" from "push `main`" (GitHub
   rulesets can, on GitHub's side) and has no "ask first".
3. **HyperHQ proxy** (proposed). The credential stays in the vault. The run gets a channel to
   HyperHQ, and HyperHQ checks each call against rules before it forwards it with the real
   credential. Works for any service, gives "ask first" and a record of every call, and taking
   access away takes effect on the next call.

2 and 3 combine: the proxy's upstream credential can be a GitHub App instead of a personal token.

## Design

### Core (service independent)

- **Upstream credential**: a vault secret named on the proxied service, never delivered to a run.
  It is handled like a worker-only secret: `materialize` skips it and `secret:` resolution refuses
  it for runs.
- **Channel**: the run already talks to HyperHQ through `mcp-stdio` (local: `<slug>.mcp.sock`;
  runner: `--url` through the front) with its run token, valid only while the run is `running`.
  The proxy uses the same channel and the same token, so local and Mac runner runs work alike.
- **Rules**: `(service, action pattern, effect)` with effect `allow`, `ask` or `deny`, set for the
  company, a department or an agent. Among all matching rules `deny` wins, then `ask`, then
  `allow`. An action without a matching rule gets the service's default (proposed: `ask`).
  The AGENT.md flags `may_push`, `may_push_protected` and `may_merge` become built-in rules here,
  so the twin token and the `settings.json` command rules are no longer needed for proxied runs.
- **Ask first** reuses the approval card (`approvals`): the call waits like `approve` does (up to
  240 s for `manual` agents; otherwise the task is blocked, the run ends and a decision wakes the
  agent). A yes covers this one call (same target key rules as today).
- **Record**: every call writes an audit row `proxy.call` (run, agent, service, action, target such
  as the repository, effect, upstream status). No request or response bodies.
- **Hardening**: only the configured upstream origin; redirects to other hosts are not followed;
  the run token is stripped and the credential added only on the way out; the credential is never
  written into responses, logs or audit rows; size and time limits per call; a rate limit per run.

### GitHub API: through the MCP layer

The `github` connector (an `http` connector to GitHub's MCP server with `Bearer secret:GITHUB_TOKEN`)
becomes a proxied connector. The run's `mcp.json` no longer carries the URL and the token but
`<exe> mcp-stdio --connector github …`, which forwards over the run's channel. The worker opens the
upstream MCP session with the real token and:

- `tools/list`: drops tools whose effect for this agent is `deny`, so the model never sees them
  (this replaces the preset's `X-MCP-Exclude-Tools: delete_repository` header,
  `web/src/views/company/model.ts`);
- `tools/call`: checks the rule for the tool name plus the target (`owner/repo` from the
  arguments), then forwards, asks or refuses.

This layer is generic: **every `http` connector with a secret header** can be proxied the same way
(Linear, Sentry, Notion, …) with rules on tool names. Only argument matching (which repository,
which project) needs a small per-service mapping, and without one the rules apply to the tool name
alone.

### Git: push through HyperHQ

`git push` needs HTTP. The task clone's push URL points at HyperHQ (a front route
`/git/<project>/…`, run token as the password through a credential helper that reads the run's
token file), and HyperHQ forwards the git smart HTTP exchange to GitHub with the real credential.
Before forwarding a `git-receive-pack` request, HyperHQ reads its command list (one
`old-id new-id ref` line per updated ref, before the pack) and checks each against the rules:

- `push refs/heads/<pattern>` (for example allow `task/*` and `feat/*`, deny `main`),
- `delete ref` (new id is all zeros), `push tag`.

Force pushes cannot be told from the command list alone. Either HyperHQ checks the ancestry in the
project's bare repo after a fetch, or the protection stays with GitHub's branch rules (open
question 4). Fetches go through the same route without rules.

Alternative to the front route: a `git-remote-hyperhq` helper that speaks over `<slug>.mcp.sock`,
so local runs need no TCP route. It is more code, and runners would still need the front route.

### What changes for agents

- `gh` and `curl` against GitHub no longer have a token in proxied runs. Agents use the `github`
  MCP tools and `git push`. An admin can still grant the raw token to a single agent; the UI then
  shows that the proxy rules do not apply to it.
- The prompt names the proxied services and the rule that applies on a refusal ("refused by
  HyperHQ rule … ; ask a person if you need it").

## Later services

- `http` connectors with a secret header: covered by the MCP layer above, rules only.
- `stdio` connectors run today inside the sandbox with the secret in their environment. To proxy
  them, the program would have to run outside the run's sandbox (on the worker, in its own
  sandbox) with only the MCP channel reaching the run. That is its own step.
- Plain HTTP APIs without an MCP server need a per-service adapter (actions and targets from
  method and path). Build one only when a service is actually needed.

## Steps and rough effort

1. Core (rules, ask, audit, upstream credential) plus the MCP proxy for `http` connectors, first
   the `github` connector, with a rules list on the connector page: about 1–1.5 weeks.
2. Git push through HyperHQ with ref rules: about 3–5 days.
3. Remove the twin token and the `settings.json` push/merge rules for proxied runs; keep them for
   unproxied ones.
4. Later and only on demand: `stdio` connectors outside the sandbox, more adapters.

## Risks

- HyperHQ holds the strong credentials. A flaw in the proxy exposes what the credential can do, so
  the proxy forwards to one fixed origin only and every route gets tests for the refusal cases.
  A compromised worker could read them already today (the vault key is the worker's).
- Upstream MCP servers rename or add tools. New tools fall under the default (`ask`), so nothing
  becomes silently allowed.
- Rules on tool names are only as good as the tool's meaning. A tool that can do several things
  (for example a generic "update file" that also writes to `main`) needs argument rules.
- Responses can still carry prompt injection from the service. That is out of scope here.

## Open questions for the owner

1. Is it fine that proxied agents lose `gh` and `curl` access to GitHub and work through the MCP
   tools and `git push`?
2. Where are rules edited: on the connector (per service, with company/department/agent
   rows), on the agent page, or both?
3. Upstream credential: a personal token, or a GitHub App right away?
4. Force pushes: HyperHQ checks the ancestry, or GitHub's branch rules handle it?
5. Default for actions without a rule: `ask` (safe, more cards) or `allow` (as today)?

## Non-goals

No change to how the vault stores values, no per-person credentials, no filtering of the
sandbox's network (that stays nftables, `ops/README.md`).
