# Claude credentials for agent runs: company and department

Date: 2026-11-12 · Status: approved by brief (the session that started this work set the scope)

## Why

The owner has API credit today and wants runs to move to their subscription when the credit runs
out, without redoing `hyperhq setup`. Today a company has exactly one CLI credential, chosen in the
wizard; a rate-limited subscription can switch to `ANTHROPIC_API_KEY_FALLBACK`, and exhausted API
credit is not detected at all. Credentials must be changeable in the UI.

## Goals

1. A company stores an API key (`ANTHROPIC_API_KEY`) and/or a subscription token
   (`CLAUDE_CODE_OAUTH_TOKEN`, from `claude setup-token`) and an order between them.
2. The worker chooses exactly one credential per run and puts only that one in the run's
   environment (in `-p` mode a set `ANTHROPIC_API_KEY` always wins in the CLI, and the CLI has no
   fallback of its own).
3. When a run fails because API credit is used up, the worker marks that credential exhausted,
   files one inbox notice, and queues the run again; it starts on the next credential.
4. A department may have an API key of its own that its runs use first.
5. Admins set, replace and remove credentials, pick the order, and see which credential is active
   and why, in the UI. Values are write-only, as for every secret.

## Non-goals

- Per-person credentials (decided: out of scope; see legal note below).
- Probing an exhausted key automatically. Credit does not come back by itself.
- More than two company credentials, Bedrock/Vertex, `ANTHROPIC_AUTH_TOKEN`, `apiKeyHelper`.

## Constraints

- Legal (code.claude.com/docs/en/legal-and-compliance): products that run agents should use API
  keys; Claude.ai credentials must not be routed "on behalf of their users". The owner knows this
  and chose company and department level only. The manual says so next to the subscription field.
- One rate-limit mechanism, generalised; no second fallback path.
- Secret values never leave the vault except into the one run that uses them.

## The signal for exhausted credit

Read from the installed CLI 2.1.312 (not recorded: no exhausted key is at hand, and fixtures are
never edited by hand). When the API answers with an error whose message contains "credit balance
is too low", the CLI emits a synthetic `assistant` event with top-level
`"error": "billing_error"` and the text `Credit balance is too low`, then a `result` with
`is_error: true`. `billing_error` is emitted for nothing else in that version. The docs
(errors page, "Credit balance is too low") describe the same message. HyperHQ already reads that
field (`stream.rs` → `RunReport.api_error`); `decide` gains `Outcome::CreditExhausted` for
`api_error == "billing_error"` on a run that did not succeed. It is not a failure (no retry count,
no attempt bump). `fake-claude` gets a `billing_error` scenario in the shape above.

## Design

### Credentials and their names

| Credential            | Secret name                    | Kind         |
|-----------------------|--------------------------------|--------------|
| company API key       | `ANTHROPIC_API_KEY`            | api_key      |
| company subscription  | `CLAUDE_CODE_OAUTH_TOKEN`      | subscription |
| department API key    | `ANTHROPIC_API_KEY:<dept id>`  | api_key      |

All three are worker-only for the grants model: no agent receives one because it lists it under
`secrets:`, and none can be granted. The worker hands the chosen one to the run as an environment
variable (`ANTHROPIC_API_KEY` for every API key, `CLAUDE_CODE_OAUTH_TOKEN` for the subscription).
Department keys bypass grants in the same way the company credential always did: a credential is
the department's own, not something an agent asks for. (My call.)

When no credential is stored at all, runs start without one and the CLI uses its own login (as
today, e.g. the dev stack). That case counts as "subscription" for the account pause.

### Order

Company setting `credential_order`: `api_key,subscription` (default) or `subscription,api_key`.
It goes through the existing settings API. A credential that is not stored is skipped.

### Choosing per run

Candidates for a run, in order: the department's key (if stored), then the company credentials in
`credential_order`. The first candidate that is available is used. A candidate is unavailable while

- it is marked **exhausted** (no end; cleared when its value is replaced or an admin clicks
  "use again"), or
- it is **rate-limited** until a time. For the subscription this is the existing account pause
  (shared with the front and other companies on the account, `ratelimit.rs`); for an API key it is
  a row of its own.

State lives in a new table `credential_state(name PK, state, since_ms, until_ms, detail)` so a
restart keeps it and the UI can say "since 14:02". The subscription's rate limit is also written
there for display; the account pause stays the authority.

The run records the credential it used (`runs.credential`, the secret name or `login`) and
`finish` works from that instead of today's `on_fallback` flag.

If a department key is exhausted or rate-limited, its runs fall through to the company chain, and
the inbox notice says so. (My call: it keeps work moving; the notice makes the cost visible.)

### The scheduler

Today `tick` stops the whole company while the subscription is paused and no fallback key works.
With department keys that becomes a per-run check: a queued run starts only when a credential is
available for its department; otherwise it stays queued. A chat is refused with the same check and
a message that says why (rate limit with minutes, or credit exhausted).

### After a run

- `CreditExhausted`: mark the used credential exhausted (only the first run to see it creates the
  notice), upsert one inbox notice of kind `credential_exhausted` (no task, so parallel runs that
  fail at once share it): "The API credit of the company API key is used up. Runs now use the
  subscription." or "... No credential is left; runs wait until an admin adds credit and clicks
  'use again', or stores another credential." Queue the run again at once with the same attempt.
- `RateLimited`: a subscription run pauses the account (and through the front, the other
  companies on it) as today; an API-key run marks only that key rate-limited until the reset.
  The run is queued again at once when another credential is available, else at the reset.
- An auth failure stays as today (blocks the task, asks to log in again).

### Legacy fallback key

At worker start: if `ANTHROPIC_API_KEY_FALLBACK` exists and `ANTHROPIC_API_KEY` does not, the
value is re-encrypted under `ANTHROPIC_API_KEY` (the vault binds the name, so an SQL rename would
not decrypt), the old secret deleted, and `credential_order` set to `subscription,api_key` when it
was not set, so existing installs stay subscription-first. If both exist, nothing moves and a
warning is logged (the old behaviour used `ANTHROPIC_API_KEY` anyway).

### API

- `GET /credentials` (company admins): the order, the company credentials (stored?, updated,
  state), each department's key (stored?, state), and the active credential for the company and
  for each department with the reason earlier ones were skipped.
- `PUT|DELETE /credentials/{api_key|subscription}` with `{value}`; `PUT|DELETE
  /departments/{id}/credential`. Stored through the vault (audited as `secret.write`).
- `POST /credentials/{name}/reset`: "use again" (clears an exhausted or rate-limited state of an
  API key).
- Replacing a value clears that credential's state.

### Departments

Merging a department drops the merged one's key (like its budget); deleting a department drops it.

### UI

- Company admin, new section **claude access**: the two company credentials with Set / Replace /
  Remove, the order as a select, a status line per credential (active, exhausted since …,
  rate-limited until …, not set), a "use again" button for exhausted ones, and the active line
  ("using subscription since 14:02: API credit exhausted").
- Department page (admins): a pane **claude access** with the department's key, Set / Replace /
  Remove, and the active line for this department.

### Setup wizard

Still asks for one credential. Its hint says the other one can be added later under
Company → claude access. Nothing else changes.

## Left to the builder

Wording of texts, layout within the existing UI parts, test structure.

## Calls I made (to check while reading)

1. Exhausted is cleared only by a new value or "use again"; no auto-probe.
2. An exhausted department key falls through to the company chain, with a notice.
3. Credentials bypass grants; agents can no longer receive them by listing them.
4. Default order is API key first.
5. No credential stored → the CLI's own login, treated like the subscription.
