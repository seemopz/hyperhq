# Spike: claude CLI behaviour (M0 Tasks 0.1 and 0.3)

Measured 2026-10-27 on macOS arm64 with Claude Code **2.1.312**, model `claude-haiku-5-5`, subscription login.
Fixtures: `crates/fake-claude/fixtures/real/*.jsonl` (hook events of the owner's personal setup removed, paths replaced by `/work` and `/home/user`).

## Invocation that works

```
claude -p --output-format stream-json --verbose \
  --model <model> --effort <effort> \
  --permission-mode auto \
  --append-system-prompt-file <file> \
  --settings '{"autoMemoryDirectory":"<dir>"}' \
  --setting-sources project \
  < briefing
```

Verified in `flags.jsonl`: `system/init` reports `permissionMode: "auto"`, `memory_paths.auto` points to the given directory, and the appended prompt took effect.

## Event types seen

| `type` / `subtype` | Notes |
|---|---|
| `system/init` | `session_id`, `model`, `permissionMode`, `apiKeySource`, `memory_paths`, `claude_code_version` |
| `system/hook_started`, `system/hook_response` | from user/project hooks; HyperHQ must keep the company user's hooks out of runs |
| `assistant` | `message.content[]` blocks: `text`, `thinking`, `tool_use` (`id`) |
| `user` | `message.content[]` blocks: `tool_result` (`tool_use_id`) |
| `rate_limit_event` | `rate_limit_info.status` (`"allowed"` seen), `resetsAt` (**Unix seconds**), `rateLimitType` (`five_hour`, …), `unifiedWindows.{five_hour,seven_day}.{utilization,resetsAt,status}` |
| `system/task_summary`, `system/post_turn_summary`, `system/thinking_tokens`, `system/task_started`, `system/task_notification`, `system/task_updated`, `system/background_tasks_changed` | informational |
| `result` | `subtype`, `is_error`, `result`, `stop_reason`, `terminal_reason`, `total_cost_usd`, `usage`, `modelUsage`, `num_turns`, `session_id`, `permission_denials`, `subagent_stats`, `result_index` |

## Findings that change the design

1. **`subtype: "success"` does not mean success.** The auth failure (`auth_error.jsonl`) ends with `subtype: "success"`, `is_error: true`, `terminal_reason: "api_error"`, exit code 1. Success = `subtype == "success" && !is_error`.
2. **Auth failure is structured.** The synthetic assistant message carries top-level `"error": "authentication_failed"` and `"is_api_error_message": true`; the text "Not logged in · Please run /login" must not be used. HyperHQ reads the `error` field of `assistant` events (expected values per Agent SDK: `authentication_failed`, `billing_error`, `rate_limit`, `invalid_request`, `server_error`, `unknown`).
3. **Rate limits arrive as `rate_limit_event`.** A run is rate-limited when `rate_limit_info.status` is anything other than `"allowed"` (e.g. `"rejected"`, not captured — no limit was hit) or an assistant event has `error: "rate_limit"`; the reset time is `rate_limit_info.resetsAt` (seconds → ms). `system/api_retry` (documented, not captured) is not a limit: the CLI retries on its own (changed 2026-12-15; before, one retry paused the credential for 15 min). `allowed_warning`-style statuses are informational only.
4. **SIGINT mid-turn is clean.** `sigint_midturn.jsonl`: a `result` with `subtype: "error_during_execution"`, `is_error: true`, `terminal_reason: "aborted_streaming"`, then exit **0**.
5. **SIGTERM mid-turn loses the result.** `sigterm_midturn.jsonl`: no `result` event, exit **143**. Confirms spec §6.2.
6. **The process can outlive its `result`.** In `sigint_midrun`/`sigterm_midrun` Bash moved `sleep 40` to the background; the CLI emitted `result` (success) and then kept running, waiting for the background task (`task_notification` later). SIGTERM at that point gave exit 143 *after* a success result — exactly the Paperclip `adapter_failed` pattern. Rules for HyperHQ: the outcome is the **last** `result` event; a run is not finished at `result` but at process exit; the silence and max-run timers keep running after a `result`; stopping always starts with SIGINT (which ended these runs with exit 0).
7. **Chat mode** (`chat_roundtrip.jsonl`, `--input-format stream-json`): one `result` per user message, a fresh `system/init` per turn, the process stays alive until stdin closes. Input line: `{"type":"user","message":{"role":"user","content":"…"}}`.
8. **Personal config leaks in by default.** Without `--setting-sources project` the owner's user hooks ran in every fixture capture. HyperHQ passes `--setting-sources project` (or narrower, see below) and `--strict-mcp-config`.

## Config isolation (Task 0.3)

From the Claude Code authentication docs (code.claude.com/docs/en/iam, read 2026-10-27):

- Linux stores the login in `$CLAUDE_CONFIG_DIR/.credentials.json` (default `~/.claude`), mode 0600; each `CLAUDE_CONFIG_DIR` has its own settings, history and login.
- `claude setup-token` prints a **one-year OAuth token** for the subscription; `CLAUDE_CODE_OAUTH_TOKEN=<token>` authenticates `-p` runs without any credentials file. It can only make model requests (enough for agent runs). `--bare` reads neither OAuth nor this token.
- Credential precedence: `ANTHROPIC_API_KEY` beats `CLAUDE_CODE_OAUTH_TOKEN`, which beats the `/login` credentials file.

**Recipe (decided, verification on Linux pending):**

| Item | Value | Status |
|---|---|---|
| Subscription credential | `CLAUDE_CODE_OAUTH_TOKEN`, created once per billing account with `claude setup-token`, stored as an encrypted instance secret, injected into the run's environment (it is a small credential, not a briefing) | docs-verified; run with the token not yet tested |
| API-key credential | `ANTHROPIC_API_KEY` the same way | docs-verified |
| Config dir | fresh per run: `CLAUDE_CONFIG_DIR=<run_dir>/claude-config` (empty, deleted after the run) — no shared writable credentials file, no user settings, no hooks, no plugins | to verify on Linux with the token |
| Settings | `--settings <run_dir>/settings.json` (memory dir, permission rules), `--setting-sources project` | verified on macOS |
| MCP | `--strict-mcp-config --mcp-config <run_dir>/mcp.json` | flag present in 2.1.312 help; behaviour to verify in M3 |
| Login expiry | token expires after one year → the run ends with `authentication_failed` → task blocked + inbox item (M1 rule); the account page shows the token's creation date | — |

Reason for the token over a shared `CLAUDE_CONFIG_DIR`: the `/login` credentials file is rewritten on refresh, so it would have to be bind-mounted read-write into every sandbox, and parallel runs would race on it. The token is read-only and per account. The residual risk (token readable inside the sandbox) is the one spec §7 already accepts.
