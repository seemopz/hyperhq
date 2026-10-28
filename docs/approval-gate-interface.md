# Approval-gate interface, version 1

An approval gate is an external service that decides whether an agent may do something risky, and may hand over a short-lived credential for it (spec §7). Torwart is the first implementation. GuildHQ works without any gate.

GuildHQ is the client. A company admin registers a gate with a base URL and a bearer token (stored as a company secret). All bodies are JSON; times are Unix milliseconds.

## Submit a request

`POST {base}/v1/requests` with `Authorization: Bearer <token>`

```json
{
  "request_id": "01a1…",          // GuildHQ's id, unique; a gate may use it to deduplicate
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
  "decidable_elsewhere": true,     // GuildHQ may offer approve/deny in its inbox
  "credential": {                  // optional, only with "approved"
    "kind": "ssh-certificate",
    "value": "…",
    "expires_ms": 1793150000000
  }
}
```

GuildHQ polls pending requests every few seconds. `approved`, `denied` and `expired` are final.

## Decide from GuildHQ

Only if the gate said `decidable_elsewhere: true`.

`POST {base}/v1/requests/{gate_id}/decision`

```json
{ "approve": true, "by": "Simon (simon@example.org)", "reason": "optional" }
```

Answer `204`. The gate may still refuse (`409` and an `error`), for example when its own policy needs its own channel; the request then stays pending there.

## What GuildHQ does with it

- The agent calls the MCP tool `request_approval`; the task is blocked and the run ends, so waiting never holds a run slot.
- The request shows in the inbox. A final state wakes the agent (trigger `approval`), which reads the outcome and any credential with `get_approval`. A credential is kept encrypted and handed only to that agent on that task, until it expires.
- Every step is in the audit log.
