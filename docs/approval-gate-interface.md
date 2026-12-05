# Approval-gate interface, versions 1 and 2

An approval gate is an external service that decides whether an agent may do something risky, and may hand over a short-lived credential for it (spec §7). Torwart is the first implementation. HyperHQ works without any gate.

HyperHQ is the client. A company admin registers a gate with a base URL and a bearer token (stored as a company secret). All bodies are JSON; times are Unix milliseconds.

## Submit a request

`POST {base}/v1/requests` with `Authorization: Bearer <token>`

```json
{
  "request_id": "01a1…",          // HyperHQ's id, unique; a gate may use it to deduplicate
  "company": "home",
  "agent": "heimdall",
  "task": { "id": "01a1…", "title": "Rotate the backup key" },
  "action": "ssh:backup-host",     // what is asked for, free text chosen by the agent
  "detail": "Replace /etc/backup/key and restart backup.timer"
}
```

Answer `201` with `{"gate_id": "…", "state": "pending"}`. Any other status is a refusal; its `error` field is shown to the agent.

## Read the state

`GET {base}/v1/requests/{gate_id}` → `200`

```json
{
  "state": "pending" | "approved" | "denied" | "expired",
  "reason": "optional text for the people and the agent",
  "decidable_elsewhere": true,     // HyperHQ may offer approve/deny in its inbox
  "credential": {                  // optional, only with "approved"
    "kind": "ssh-certificate",
    "value": "…",
    "expires_ms": 1793150000000
  }
}
```

HyperHQ polls pending requests every 10 seconds. `approved`, `denied` and `expired` are final.

## Decide from HyperHQ

Only if the gate said `decidable_elsewhere: true`.

`POST {base}/v1/requests/{gate_id}/decision`

```json
{ "approve": true, "by": "Simon (simon@example.org)", "reason": "optional" }
```

Answer `204`. The gate may still refuse (`409` and an `error`), for example when its own policy needs its own channel; the request then stays pending there.

## What HyperHQ does with it

- The agent calls the MCP tool `request_approval`; the task is blocked and the run ends, so waiting never holds a run slot.
- The request shows in the inbox. A final state wakes the agent (trigger `approval`), which reads the outcome and any credential with `get_approval`. A credential is kept encrypted and handed only to that agent on that task, until it expires.
- Every step is in the audit log.

## Version 2

HyperGate (architecture §8.11) speaks version 2. HyperHQ uses it only for the gate named `hypergate`; every other gate keeps version 1 as described above, unchanged.

### Submit

The same `POST {base}/v1/requests`, without `action` and `detail`. These fields are always sent:

```json
{
  "request_id": "01a1…",
  "kind": "read",                  // "read" | "routine" | "command" | "session"
  "target": "web01",               // a server the gate knows
  "company": "home",
  "agent": "heimdall",
  "task": { "id": "01a1…", "title": "Why is nginx down?" }
}
```

Each kind adds its own fields; a field that does not apply is left out, not sent as `null`:

| `kind` | Fields | Decided by |
|---|---|---|
| `read` | `name` (e.g. `unit-logs`), `args` (optional, text values, e.g. `{"unit": "nginx", "since": "1h"}`) | nobody: a fixed list, free |
| `routine` | `name` of a routine command; no `reason` | nobody, up to the gate's limit; above it the owner |
| `command` | exactly one of `command` (one line) or `script` (bash, at most 64 KiB of printable ASCII, tabs and newlines), and `reason` | the owner, in HyperGate's bot |
| `session` | `minutes` (1–120, HyperHQ sends 30 if the agent names none), `public_key` (exactly `ssh-ed25519 <68 base64 characters>`, no comment), `reason` | the owner, in HyperGate's bot |

- `request_id` makes the request idempotent: a repeated submit with the same id returns the same request, and what it asks for runs at most once.
- The `201` answer `{"gate_id", "state"}` may already carry a final state, for example for a read. Refusals carry `{"error"}` as in version 1.

### Read the state

`GET {base}/v1/requests/{gate_id}` answers as in version 1, with `decidable_elsewhere: false` (HyperHQ never decides) and, once something ran, a `result`:

```json
{
  "state": "approved",
  "reason": null,
  "decidable_elsewhere": false,
  "result": {
    "exit_code": 0,                // null: unknown (target not reached, connection lost, gate restarted)
    "output": "…",                 // the last 32 KiB of stdout and stderr together
    "truncated": false             // true if the start was cut
  }
}
```

A request that is running reads as `pending`. `POST …/decision` answers `409`.

An approved `session` carries no `result` but a `credential` (as in version 1) of kind `ssh-session`, whose `value` is a JSON string and whose `expires_ms` is the session's end on the target:

```json
{"name": "web01", "user": "hg-s-0a1b2c3d", "host": "192.0.2.7", "port": 22, "host_key": "ssh-ed25519 AAAA…"}
```

HyperHQ does not use `name`: the ssh alias is the `target` it asked for. HyperHQ keeps the credential until `expires_ms`, but at most 130 minutes after it sees the approval. It takes the other values only in this shape: `user` `hg-s-` and 8 lowercase hex digits, `host` of `A-Z a-z 0-9 . : -` not starting with `-`, `port` 1–65535, `host_key` `ssh-ed25519 <base64>` on one line. Anything else writes nothing and the agent is told the answer cannot be used.

### What HyperHQ does with it

- The agent calls `server_read`, `server_run` or `server_session`. The call polls every second for up to 4 minutes, and a final state comes back as the tool result.
- For a session HyperHQ makes the key pair. The private half stays in its vault (`gate-key:<request id>`, never handed to a run as a secret, never settable or removable through the Secrets API) and goes away with the credential, or at once if the request is denied, expires or is refused. On approval the private key, the host key and an ssh config are written into the asking run's private directory, and the agent gets the line `ssh -F '<config>' <name>`, never the key.
- Any answer other than `2xx` is a refusal and is not sent again, so a request refused while HyperGate is stopped (`503`) never runs after a resume. Only a submit without an answer (timeout, no connection) is sent again, with the same `request_id`, until the gate answers. The gate must therefore take a repeated `request_id` as the same request.
- Without a final state in time, the task is blocked, the inbox shows an item without buttons and the run ends. The poll loop then wakes the agent with the final state, and `get_approval` returns its `result`.
