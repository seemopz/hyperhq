# Plan: Claude credentials (company + department)

Spec: `docs/superpowers/specs/2026-11-12-claude-credentials-design.md`. TDD per step; each step
ends with `cargo test --workspace` green.

1. **Outcome.** `Outcome::CreditExhausted` (`credit_exhausted`) in `run/outcome.rs` for
   `api_error == "billing_error"` without success; extend `decide_table`. `fake-claude`
   scenario `billing_error`.
2. **Credentials module** `worker/credentials.rs`: names, `Cred`, `candidates(c, dept)`,
   `state` table (migration `028_credentials.sql`: `credential_state`, `runs.credential`),
   `choose(c, dept, account_paused, now)`, `mark_exhausted`, `mark_limited`, `reset`,
   `migrate_fallback(vault, c)`. Unit tests: company order, department override, exhausted skip,
   rate-limit expiry, no credential → login.
3. **Secrets.** Credentials become worker-only (not grantable, never files); `materialize` no
   longer special-cases `ENV_SECRETS`; `Vault::put` clears the credential's state.
   Setting `credential_order` in `domain::SETTINGS`.
4. **Scheduler.** `process_setup` picks the credential and returns it (replaces `on_fallback`);
   `tick` checks per run; `finish` handles `CreditExhausted` and generalised `RateLimited`;
   `note_rate_limit` by credential; chat uses the same. Remove `fallback_paused_until`.
   Tests: switch after exhausted credit (requeue + notice + next run gets the subscription),
   department key used, subscription rate limit still pauses.
5. **Departments.** Merge/delete drop the key.
6. **API.** `/credentials` endpoints; tests.
7. **UI.** `views/company/Credentials.tsx` (company section + department pane), router section,
   model types, a small test.
8. **Setup, docs.** Wizard hint; `docs/manual.md`, `docs/architecture.md` § rate limits,
   `TODO.md` item 1.
9. **Verify.** fmt, clippy, `cargo test --workspace`, `pnpm test`, `pnpm typecheck`; commit; ask
   before push/PR.

## Revision (ordered lists, 2026-11-12)

10. `credentials` table in migration 028 (unreleased), rows instead of fixed secret names; vault
    secret `claude:<id>`; `migrate_legacy` at start; secrets API refuses and hides credential names.
11. API: `GET/POST /credentials`, `PATCH/DELETE /credentials/{id}`, `PUT /credentials/order`,
    `POST /credentials/{id}/reset`.
12. UI: one list component for company and department: j/k cursor, J/K move with undo, pointer
    drag handle (mouse and touch), Move up/down buttons; `reorder` helper with a test.
