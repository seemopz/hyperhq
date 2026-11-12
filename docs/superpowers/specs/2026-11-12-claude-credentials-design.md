# Claude credentials for agent runs: company and department

Date: 2026-11-12 · Status: approved by brief (the session that started this work set the scope)

## Why

The owner has API credit today and wants runs to move to their subscription when the credit runs
out, without redoing `hyperhq setup`. Today a company has exactly one CLI credential, chosen in the
wizard; a rate-limited subscription can switch to `ANTHROPIC_API_KEY_FALLBACK`, and exhausted API
credit is not detected at all. Credentials must be changeable in the UI.

## Goals

1. A company keeps an ordered list of any number of credentials: API keys and subscription
   tokens (from `claude setup-token`). The admin sets the order by dragging or with keys.
2. The worker chooses exactly one credential per run and puts only that one in the run's
   environment (in `-p` mode a set `ANTHROPIC_API_KEY` always wins in the CLI, and the CLI has no
   fallback of its own).
3. When a run fails because API credit is used up, the worker marks that credential exhausted,
   files one inbox notice, and queues the run again; it starts on the next credential.
4. A department may have a list of its own that its runs use first.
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

### Credentials: ordered lists (revised 2026-11-12)

The owner asked for more than "API key or subscription first": any number of credentials per level
in one list whose order the admin sets by dragging ("subscription first, or API key 1 first, or
API key 3 in place 5"). So a credential is a row, not a fixed secret name:

`credentials(id, department_id NULL = company, kind api_key|subscription, label, position,
created_ms)`. Its value is the vault secret `claude:<id>`, set and replaced only through the
credentials API (the generic secrets API refuses `claude:*` and the old fixed names, and the
secrets list hides them). Labels default to "API key 2", "Subscription"; admins rename them.

All credentials are worker-only for the grants model: no agent receives one because it lists it
under `secrets:`, and none can be granted. The worker hands the chosen one to the run as
`ANTHROPIC_API_KEY` (api_key) or `CLAUDE_CODE_OAUTH_TOKEN` (subscription). Department lists bypass
grants the same way the company credential always did. (My call.)

When no credential is stored at all, runs start without one and the CLI uses its own login (as
today, e.g. the dev stack). That case counts as a subscription.

### Choosing per run

Candidates for a run: its department's list top to bottom, then the company list top to bottom.
The first available one is used. A credential is unavailable while

- it is marked **exhausted** (no end; cleared when its value is replaced or an admin clicks
  "use again"), or
- it is **rate-limited** until a time (its own row in `credential_state`).
- Subscription credentials and the CLI login also wait while the account is paused (the existing
  front-wide pause, `ratelimit.rs`): a subscription rate limit still pauses the account and, through
  the front, other companies on it. Shortcut: two subscription tokens of *different* accounts
  therefore pause together; upgrade when someone stores tokens of several accounts.

State lives in `credential_state(name PK, state, since_ms, until_ms)` keyed by credential id, so a
restart keeps it and the UI can say "since 14:02". The run records the credential id it used
(`runs.credential`, or `login`) and `finish` works from that.

An exhausted or rate-limited department credential falls through to the rest of the department
list and then to the company list; the inbox notice says so. (My call.)

### Old fixed secrets

At worker start the old secrets become list rows (re-encrypted under `claude:<id>`; the vault
binds the name, so an SQL rename would not decrypt), and the old secrets are deleted:
`ANTHROPIC_API_KEY` and `CLAUDE_CODE_OAUTH_TOKEN` (API key first; subscription first when
`ANTHROPIC_API_KEY_FALLBACK` exists, which then becomes the API key after it), and
`ANTHROPIC_API_KEY:<dept>`. The setup wizard keeps writing one fixed secret; the next worker start
turns it into the company list's first row.

### The scheduler

Today `tick` stops the whole company while the subscription is paused and no fallback key works.
With department lists that becomes a per-run check: a queued run starts only when a credential is
available for its department; otherwise it stays queued. A chat is refused with the same check and
a message that says why (rate limit with minutes, or credit exhausted).

### After a run

- `CreditExhausted`: mark the used credential exhausted (only the first run to see it creates the
  notice), upsert one inbox notice of kind `credential_exhausted` (no task, so parallel runs that
  fail at once share it): "The credit of API key 1 is used up. Runs now use Subscription." or "... No credential is left; runs wait until an admin adds credit and clicks
  'use again', or stores another credential." Queue the run again at once with the same attempt.
- `RateLimited`: a subscription run pauses the account (and through the front, the other
  companies on it) as today; an API-key run marks only that key rate-limited until the reset.
  The run is queued again at once when another credential is available, else at the reset.
- An auth failure stays as today (blocks the task, asks to log in again).

### API (company admins)

- `GET /credentials`: the company list and each department's list (label, kind, position, set
  time, state), and the active credential for the company and each department with the reason
  earlier ones were skipped. Values never come out.
- `POST /credentials` `{kind, value, label?, department_id?}`: appends to the end of that list.
- `PATCH /credentials/{id}` `{value?, label?}`: a new value also clears the state.
- `DELETE /credentials/{id}`.
- `PUT /credentials/order` `{department_id?, ids}`: the full list of that level in its new order.
- `POST /credentials/{id}/reset`: "use again".

### Departments

Merging a department drops the merged one's list (like its budget); deleting a department drops it.

### UI

- Admin → **Claude access**: the company list. Each row: label, kind, state (active, credit used
  up since …, rate-limited until …), Replace / Rename / Remove, "Use again" when used up. The
  active line above it ("Runs use API key 2 since 14:02: API key 1: credit used up since 14:02").
- Reordering, as on the Board: j/k moves the cursor, J/K moves the selected credential with an
  undo toast; a drag handle works with mouse and touch (pointer events, so phones work);
  each row also has Move up / Move down buttons as the accessible alternative.
- Department page (admins): a pane **claude access** with the department's own list, same
  controls, and the active line for this department.

### Setup wizard

Still asks for one credential. Its hint says the other one can be added later under
Admin → Claude access. Nothing else changes.

## Left to the builder

Wording of texts, layout within the existing UI parts, test structure.

## Calls I made (to check while reading)

1. Exhausted is cleared only by a new value or "use again"; no auto-probe.
1a. Subscription tokens share the account pause (see shortcut above).
2. An exhausted department key falls through to the company chain, with a notice.
3. Credentials bypass grants; agents can no longer receive them by listing them.
4. Old installs: API key first, unless they had the fallback key (subscription first).
5. No credential stored → the CLI's own login, treated like the subscription.
