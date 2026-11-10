# Usernames Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every person gets a lowercase, changeable username (the only login), an e-mail (contact only) and a full name (display only); directory accounts are linked by the directory's stable id and disabled when their entry disappears.

**Architecture:** `users` gains `username`, `directory_id` and `directory_missing`. Login resolves the typed username in `users` first: local accounts check their argon2 hash, directory accounts bind against LDAP by their stored id; unknown names fall back to an LDAP search by uid. An hourly front job compares directory accounts with the ids present in LDAP. References everywhere stay on `users.id`.

**Tech Stack:** Rust (axum, rusqlite, ldap3, clap), React + TypeScript (vitest).

**Spec:** `docs/superpowers/specs/2026-11-10-usernames-design.md`

## Global Constraints

- Username: trimmed, lowercased, then `a-z`, `0-9`, `.`, `_`, `-`; starts with a letter; 1–32 characters. Unique across all users.
- Login uses the username only; the e-mail is never a login and is not unique.
- Nothing keys data on username or e-mail; references use `users.id`.
- Directory accounts never sign in with a local password.
- LDAP config defaults: `uid_attribute = "uid"`, `id_attribute = "entryUUID"`.
- Setup suggests the username `admin`.
- Done = `cargo test --workspace` and `pnpm test` (in `web/`) pass; `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` are clean before every commit.
- Commits: `type(scope): what`, no Co-Authored-By. Branch `feat/usernames` (already exists, on top of `feat/onboarding`).
- Code, comments, docs in English. Don't edit `target/`, `web/dist/`, `crates/fake-claude/fixtures/`.

## Review Focus

1. An LDAP outage or a failing search during the hourly job → nobody gets disabled (Task 4 test `nothing_changes_when_the_directory_returns_nobody`, and the loop only calls `apply_presence` on `Ok`).
2. A uid that is not a valid username (`1abc`, `Simon H`) → first sign-in creates a sanitized fallback name, and signing in again with the same uid reaches the same account (Task 3 test `an_unusable_uid_gets_a_fallback_and_still_signs_in`).
3. A local username equal to an LDAP uid (`admin`) → the LDAP password never opens the local account and LDAP never creates a second `admin` (Task 3 test `a_local_username_shadows_the_same_uid`).
4. Typed username with capitals or spaces (` Ada `) → same account and one shared failure count (Task 2 test `login_ignores_case_and_spaces`).
5. An admin-disabled directory account that is present in LDAP stays disabled (Task 4 test `admin_disabled_stays_disabled`).

---

### Task 1: Confirm LLDAP returns `entryUUID` (gate)

No code. Everything from Task 3 on relies on it.

- [ ] **Step 1:** Ask the owner to run against their LLDAP (or run it if the host is reachable from this machine):

```bash
ldapsearch -H ldaps://<lldap-host>:6360 -D '<bind_dn>' -W -b '<base_dn>' '(uid=<some person>)' entryUUID uid mail
```

Expected: the entry with a line `entryUUID: <uuid>`. If it is missing (also try `uuid`), **stop and report to the owner**; do not continue with Task 3.

---

### Task 2: Local usernames: schema, auth, login, user creation

**Files:**
- Modify: `crates/hyperhq/src/db/migrations/instance/002_users.sql` (drop `UNIQUE` on `email`)
- Create: `crates/hyperhq/src/db/migrations/instance/008_usernames.sql`; register in `crates/hyperhq/src/db/mod.rs` `INSTANCE_MIGRATIONS`
- Modify: `crates/hyperhq/src/auth.rs`, `crates/hyperhq/src/front.rs` (`login`, `change_password`, `create_user`, `list_users`, `pub fn add_user`, tests), `crates/hyperhq/src/main.rs` (`UserAdd`), `crates/hyperhq/src/system.rs` (test callers), `crates/hyperhq/src/setup.rs` (`user-add` call only; pass `admin` for now, Task 6 asks for it)
- Modify: `crates/hyperhq/tests/support/mod.rs`, `crates/hyperhq/tests/e2e.rs:295`, `crates/hyperhq/tests/paperclip_regressions.rs`, `scripts/dev-stack.sh`, `scripts/try-local.sh`

**Interfaces:**
- Produces:
  - `auth::User { id: String, username: String, email: String, name: String, instance_admin: bool }` (serialized to the API as-is)
  - `auth::valid_username(raw: &str) -> anyhow::Result<String>` (normalized name or the rule as error text)
  - `auth::add_user(c, username: &str, email: &str, name: &str, password: &str, instance_admin: bool) -> anyhow::Result<User>`
  - `auth::Account` enum: `Local { user: User, hash: String, disabled: bool }`, `Directory { user: User, directory_id: Option<String>, disabled: bool }`, `Unknown`
  - `auth::Lookup` = `Throttled | Found(Account)`; `auth::login_lookup(c, login: &str) -> anyhow::Result<Lookup>` (counts the attempt as today, finds by `valid_username(login)`; an invalid name is `Unknown`)
  - `auth::login_check(account: Account, password: &str) -> Option<User>`: only `Local` can pass; everything else runs the dummy verify and returns `None`
  - `auth::login_record` / `auth::login` keep their shapes with `login: &str` instead of `email`
  - `front::add_user(cfg, username, email, name, password, instance_admin) -> anyhow::Result<String>`
  - API: `POST /auth/login {username, password}`; 401 text `invalid username or password`; `POST /api/users {username, email, name, password}`; `GET /api/users` rows gain `username`
  - CLI: `admin user-add <username> --email <e> --name <n> [--instance-admin]`

- [ ] **Step 1: Write the failing tests** in `auth.rs` `mod tests` (adapt every existing test to the new `add_user` signature and to logging in by username):

```rust
#[test]
fn usernames_are_normalized_and_checked() {
    assert_eq!(valid_username(" Ada.L ").unwrap(), "ada.l");
    for bad in ["", "1ada", "ada lovelace", "ada@example.org", &"a".repeat(33)] {
        assert!(valid_username(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn login_ignores_case_and_spaces() {
    let c = db();
    add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
    assert!(matches!(login(&c, " ADA ", "correct horse battery").unwrap(), Login::Ok { .. }));
    for _ in 0..5 { login(&c, "ada", "wrong").unwrap(); }
    assert!(matches!(login(&c, "Ada", "correct horse battery").unwrap(), Login::Throttled));
}

#[test]
fn e_mail_is_no_login_and_may_repeat() {
    let c = db();
    add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
    add_user(&c, "admin", "ada@example.org", "Admin", "another long password", true).unwrap();
    assert!(matches!(login(&c, "ada@example.org", "correct horse battery").unwrap(), Login::Invalid));
    assert!(add_user(&c, "ADA", "x@example.org", "Other", "correct horse battery", false).is_err(), "taken");
}

#[test]
fn directory_accounts_never_use_a_local_password() {
    let c = db();
    add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
    c.execute("UPDATE users SET directory=1", []).unwrap();
    assert!(matches!(login(&c, "ada", "correct horse battery").unwrap(), Login::Invalid));
}
```

- [ ] **Step 2:** `cargo test -p hyperhq --lib auth::` → FAIL (compile errors on the new signatures).

- [ ] **Step 3: Implement.**
  - `002_users.sql`: drop `UNIQUE` from `email`, comment `-- not unique: the username is the login`. No instance exists; old dev databases keep the constraint, harmless. (shortcut: edits an applied migration, acceptable only because no instance runs yet.)
  - `008_usernames.sql`: `ALTER TABLE users ADD COLUMN username TEXT NOT NULL DEFAULT ''`; backfill dev rows with `lower(substr(email, 1, instr(email, '@') - 1))`; `CREATE UNIQUE INDEX users_username ON users(username)`; `ADD COLUMN directory_id TEXT` + `CREATE UNIQUE INDEX users_directory_id ON users(directory_id)`; `ADD COLUMN directory_missing INTEGER NOT NULL DEFAULT 0` (comment: set by the directory job, kept apart from `disabled`, which belongs to admins).
  - `session_user` additionally requires `u.directory_missing=0`; every `SELECT` building a `User` reads `username`.
  - `front::login`: body field `username`; routes `Local` through `login_check` as today. `Directory`/`Unknown` keep today's LDAP call for now (Task 3 replaces it). `change_password` looks up `user.username`.
  - `create_user`, `list_users`, `pub fn add_user`, `main.rs` `UserAdd { username, email: --email, name, instance_admin }`; audit detail gains `"username"`.
  - Callers: tests in `front.rs`/`system.rs`/`tests/`, support `ADMIN_USERNAME = "admin"` with `login(username, …)`, `e2e.rs` `user-add eve --email eve@example.org --name Eve`, `dev-stack.sh` `user-add dev --email dev@example.org --name Dev --instance-admin`, `try-local.sh` asks for a username (default `admin`) and passes it.

- [ ] **Step 4:** `cargo test --workspace` → PASS.

- [ ] **Step 5:** fmt + clippy clean, then commit `feat(auth): usernames as the only login`.

---

### Task 3: Directory accounts linked by stable id

**Files:**
- Modify: `crates/hyperhq/src/ldap.rs` (config, `DirUser`, `authenticate`, fake server, tests), `crates/hyperhq/src/auth.rs` (`directory_user`, tests), `crates/hyperhq/src/front.rs` (`login`, `directory_login`), `crates/hyperhq/tests/paperclip_regressions.rs`, `ops/hyperhq.toml.example`

**Interfaces:**
- Consumes: `auth::Account`, `auth::valid_username` (Task 2)
- Produces:
  - `LdapConfig.uid_attribute: String` (default `"uid"`), `LdapConfig.id_attribute: String` (default `"entryUUID"`)
  - `ldap::DirUser { id: String, uid: String, email: String, name: String, groups: Vec<String> }`
  - `ldap::Who<'a>` = `Uid(&'a str) | Id(&'a str)`; `ldap::authenticate(cfg, who: Who<'_>, password: &str) -> anyhow::Result<Option<DirUser>>` (filter `(<uid_attribute>=…)` or `(<id_attribute>=…)`, requests `id_attribute` and `uid_attribute`; an entry without the id attribute is an error)
  - `auth::directory_user(c, du: &ldap::DirUser, instance_admin: Option<bool>) -> anyhow::Result<Option<User>>`
  - `auth::free_username(c, uid: &str) -> anyhow::Result<String>` (sanitized uid, then `-2`, `-3`, … until unused)

- [ ] **Step 1: Write the failing tests.**
  - `ldap.rs`: the fake `Person` gains `id`; the fake search also matches on `id`, and serves `entryUUID` and `uid`. Rewrite `sign_in_against_a_directory` to cover `Who::Uid("ada")` and `Who::Id(<ada's id>)` returning `DirUser { id, uid: "ada", .. }`, wrong password, unknown person; an ambiguous uid still returns `None`.
  - `auth.rs`:

```rust
fn du(id: &str, uid: &str, mail: &str) -> crate::ldap::DirUser {
    crate::ldap::DirUser { id: id.into(), uid: uid.into(), email: mail.into(), name: "Ada L".into(), groups: vec![] }
}

#[test]
fn directory_accounts_follow_their_id_through_changes() {
    let c = db();
    let first = directory_user(&c, &du("u-1", "ada", "ada@example.org"), None).unwrap().unwrap();
    assert_eq!(first.username, "ada");
    let again = directory_user(&c, &du("u-1", "lovelace", "new@example.org"), None).unwrap().unwrap();
    assert_eq!((again.id, again.username.as_str(), again.email.as_str()), (first.id, "lovelace", "new@example.org"));
}

#[test]
fn a_local_username_shadows_the_same_uid() {
    let c = db();
    let local = add_user(&c, "admin", "a@example.org", "Admin", "correct horse battery", true).unwrap();
    let dir = directory_user(&c, &du("u-9", "admin", "lldap@example.org"), None).unwrap().unwrap();
    assert_ne!(dir.id, local.id);
    assert_eq!(dir.username, "admin-2");
}

#[test]
fn an_unusable_uid_gets_a_fallback_and_still_signs_in() {
    let c = db();
    let u = directory_user(&c, &du("u-2", "1 Ada", "x@example.org"), None).unwrap().unwrap();
    assert!(valid_username(&u.username).is_ok());
    let again = directory_user(&c, &du("u-2", "1 Ada", "x@example.org"), None).unwrap().unwrap();
    assert_eq!((again.id, again.username), (u.id, u.username));
}

#[test]
fn a_linked_local_account_is_bound_by_username_and_keeps_its_id() {
    let c = db();
    let local = add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
    c.execute("UPDATE users SET directory=1 WHERE id=?1", [&local.id]).unwrap();
    let u = directory_user(&c, &du("u-3", "ada", "ada@example.org"), None).unwrap().unwrap();
    assert_eq!(u.id, local.id);
}
```

  Disabled accounts still return `None` (keep that assertion from the old test). Replace `paperclip_regressions.rs::a_local_user_linked_to_ldap_keeps_its_id` with the same scenario through the new signature (keep its doc comment). Front test for "Review Focus 3": with the fake directory holding uid `admin`, `POST /auth/login {"username":"admin","password":<ldap pw>}` → 401, and `/api/users` lists no second account.

- [ ] **Step 2:** `cargo test -p hyperhq --lib ldap:: auth::` → FAIL.

- [ ] **Step 3: Implement.**
  - `directory_user` order: row with `directory_id = du.id` (disabled → `None`; else update username to `valid_username(uid)` when valid and free, email, name, `directory_missing=0`) → else a row with `directory=1 AND directory_id IS NULL AND username = valid_username(uid)` (bind `directory_id`, then update as above) → else create via `add_user(free_username(uid), …, random password)` with `directory=1, directory_id`. A clash is logged with `tracing::warn!` naming uid and chosen username. Admin flag as today.
  - `front::login`: `Local` as in Task 2. `Directory { directory_id: Some(id), disabled: false }` → `ldap::authenticate(cfg, Who::Id(&id), pw)`. `Directory { directory_id: None, disabled: false }` → `Who::Uid(&user.username)`. `Unknown` with `[ldap]` → `Who::Uid(login.trim())`. Without `[ldap]`, or disabled: the dummy verify, `Invalid`. Any `Some(du)` goes through `directory_login`.
  - `ops/hyperhq.toml.example`: document `uid_attribute` / `id_attribute` in the `[ldap]` block.

- [ ] **Step 4:** `cargo test --workspace` → PASS.

- [ ] **Step 5:** fmt + clippy, commit `feat(ldap): link directory accounts by entryUUID`.

---

### Task 4: Disable accounts missing from the directory

**Files:**
- Create: `crates/hyperhq/src/directory.rs` (register in `lib.rs`)
- Modify: `crates/hyperhq/src/ldap.rs` (`present_ids`, fake presence search), `crates/hyperhq/src/front.rs` (`serve` spawns the loop when `cfg.ldap` is set)

**Interfaces:**
- Consumes: `LdapConfig.id_attribute` (Task 3)
- Produces:
  - `ldap::present_ids(cfg) -> anyhow::Result<std::collections::HashSet<String>>` (service bind, filter `(<id_attribute>=*)` under `base_dn`, requests only the id)
  - `directory::apply_presence(c: &Connection, present: &HashSet<String>) -> anyhow::Result<Vec<String>>` (ids of users whose state changed)
  - `directory::sync_loop(st: Arc<FrontState>)` (every hour; `present_ids` error → `tracing::warn!`, no change)

- [ ] **Step 1: Write the failing tests** in `directory.rs`:

```rust
#[test]
fn missing_entries_are_disabled_and_come_back() { /* two directory users u-1, u-2 with a session each;
   apply_presence({"u-1"}) → u-2 has directory_missing=1, no sessions, an instance_audit row 'user.directory_missing';
   apply_presence({"u-1","u-2"}) → u-2 directory_missing=0, audit 'user.directory_back' */ }

#[test]
fn nothing_changes_when_the_directory_returns_nobody() { /* apply_presence(&HashSet::new()) with directory users → Ok(vec![]), all unchanged */ }

#[test]
fn admin_disabled_stays_disabled() { /* disabled=1 by admin, id present → disabled stays 1 */ }

#[test]
fn local_accounts_are_never_touched() { /* a local user, empty-but-nonempty presence set → unchanged */ }
```

  `ldap.rs`: a fake-server test that `present_ids` returns every person's id.

- [ ] **Step 2:** `cargo test -p hyperhq --lib directory:: ldap::` → FAIL.

- [ ] **Step 3: Implement** `apply_presence` in one transaction; only rows with `directory_id IS NOT NULL` are considered; an empty `present` with at least one such row returns `Ok(vec![])` after `tracing::warn!`. Audit actor `system:directory`. `sync_loop` follows `system::check_loop`'s shape.

- [ ] **Step 4:** `cargo test --workspace` → PASS.

- [ ] **Step 5:** fmt + clippy, commit `feat(ldap): disable accounts whose directory entry is gone`.

---

### Task 5: Rename usernames (API + CLI)

**Files:**
- Modify: `crates/hyperhq/src/auth.rs`, `crates/hyperhq/src/front.rs` (`UserPatch`, `update_user`, `pub fn rename_user`, tests), `crates/hyperhq/src/main.rs`

**Interfaces:**
- Consumes: `valid_username` (Task 2)
- Produces:
  - `auth::rename_user(c, user_id: &str, raw: &str) -> anyhow::Result<String>` (new normalized name; errors: invalid, taken (`username "x" is taken`), directory account (`this person's username follows the directory`))
  - `PATCH /api/users/{id}` accepts `username: Option<String>`; allowed on oneself; audit `user.update` `{"username": new}`
  - `front::rename_user(cfg, old: &str, new: &str) -> anyhow::Result<()>`; CLI `admin user-rename <old> <new>` (audit actor `system:admin-cli`)

- [ ] **Step 1: Write the failing tests:** `auth.rs` `renaming_keeps_sessions_and_moves_the_login` (rename `ada`→`Lovelace` → returns `lovelace`; existing session still resolves; login `ada` → `Invalid`, login `lovelace` → `Ok`; rename to a taken name and of a directory account → `Err`). `front.rs`: extend `instance_admins_manage_users` with a self-rename via PATCH → 204 and `/auth/me` shows the new username; a non-admin PATCH → 403 as today.

- [ ] **Step 2:** run them → FAIL.

- [ ] **Step 3: Implement** the three functions and the CLI arm.

- [ ] **Step 4:** `cargo test --workspace` → PASS.

- [ ] **Step 5:** fmt + clippy, commit `feat(auth): rename usernames`.

---

### Task 6: Setup wizard asks for the username

**Files:**
- Modify: `crates/hyperhq/src/setup.rs` (`Answers`, `ask_all` step 3, `user-add` args, closing screen, tests)

**Interfaces:**
- Consumes: `auth::valid_username`, CLI `user-add <username> --email …` (Task 2)

- [ ] **Step 1:** In the setup tests, `answers()` gains `username: "admin".into()`; add `assert` on the args `setup` builds for `user-add` if a helper exists, else extract `fn user_add_args(a: &Answers) -> Vec<String>` and test it returns `["user-add", "admin", "--email", "ada@example.org", "--name", "Ada Lovelace", "--instance-admin"]`.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement.** Step 3 asks `Username [admin]` (check via `valid_username`, store the normalized value), then `E-mail`, `Full name`, password. Hint: `Your local login. It keeps working when LDAP is down.` Closing screen `Login   <username>`.
- [ ] **Step 4:** `cargo test --workspace` → PASS.
- [ ] **Step 5:** fmt + clippy, commit `feat(setup): ask for a username, suggest admin`.

---

### Task 7: Web UI

**Files:**
- Modify: `web/src/api.ts` (`User.username`), `web/src/App.tsx:190` (prompt `user.username`), `web/src/App.tsx:288` (`Signed in as` username), `web/src/views/Login.tsx` (state `username`, body `{username, password}`, drop `inputMode="email"`, prompt line `hyperhq login: <username>`), `web/src/views/company/model.ts` (`InstanceUser.username`), `web/src/views/company/Members.tsx` (new-login form: Username field first, lowercased on change like `Agents.tsx:230`; candidates `{u.name} ({u.username})`; `Rename` button next to `Reset password` for local accounts incl. oneself → modal `rename <name>` PATCHing `{username}`), tests in `web/src/views/Login.test.ts`, `web/src/views/Company.test.ts`

- [ ] **Step 1: Write the failing tests:** `Login.test.ts`: `loginError(new ApiError(401, "invalid username or password"))` → `"Login incorrect"`; the rendered login has no `inputmode="email"`. `Company.test.ts` (or a new `Members.test.ts` following its pattern): the new-login modal renders a `Username` field before `E-mail`.
- [ ] **Step 2:** `cd web && pnpm test` → FAIL.
- [ ] **Step 3: Implement** the listed changes; colours and spacing only through CSS variables in `web/src/styles.css`.
- [ ] **Step 4:** `pnpm test && pnpm typecheck` → PASS.
- [ ] **Step 5:** commit `feat(web): usernames in prompt, login and members`.

---

### Task 8: Docs and full check

**Files:**
- Modify: `docs/architecture.md` (login body `{username,password}` at ~357, `user-add`/`user-rename` rows at ~892, LDAP section ~801: link by `id_attribute`, hourly presence job, local username shadows uid), `ops/README.md` (First start `user-add admin --email … --name …`; LDAP paragraph: login by username, LLDAP's own `admin` cannot sign in while the local `admin` exists, the local admin is the break-glass login), `docs/manual.md` (login wording, if it mentions e-mail login), `TODO.md` only if something was deferred.

- [ ] **Step 1:** Update the docs.
- [ ] **Step 2:** `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && (cd web && pnpm test && pnpm typecheck && pnpm build)` → all pass.
- [ ] **Step 3:** commit `docs: usernames and directory linking`.
