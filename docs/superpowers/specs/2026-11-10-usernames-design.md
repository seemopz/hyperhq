# Usernames

## Intent

Today a person in HyperHQ has an e-mail (the login) and a name (free text, shown everywhere), and
a directory (LDAP) sign-in is tied to a HyperHQ account by e-mail. LLDAP, which HyperHQ signs in
against, knows three things per person: uid, mail and display name. The owner wants HyperHQ to
have the same three:

- **username**: lowercase, unique, what people work with (top of the UI, profile URLs, login);
- **e-mail**: contact and notifications only;
- **full name**: cosmetic only, used wherever a person is shown or marked.

and wants directory accounts to survive changes in the directory: a changed e-mail, uid or name in
LLDAP must not break or orphan the HyperHQ account.

## Decided with the owner

- The shell prompt at the top of the UI (`web/src/App.tsx`, today `{user.name}@hyperhq`) shows the
  **username**: `simon@hyperhq`.
- Everywhere else a person is displayed or marked (comments, chat, assignee, members, audit log)
  shows the **full name**, as the UI does today with `name`.
- Future profile links carry the **username** in the URL (e.g. `/people/simon`). There are no
  profile pages yet; this only means usernames must be URL-safe.
- **Login uses the username only**, for local and directory accounts alike; the e-mail is not a
  login. Chosen because a username always names exactly one account, so a local and a directory
  account may share an e-mail without any ambiguity. Login by e-mail can be added later if missed.
- **References use the internal user id** (`users.id`, UUID v7), never the username. A username
  **can change** without breaking members, comments, assignments or audit entries; only old
  profile URLs break, which is accepted.
- Usernames are always lowercase: input is **converted** to lowercase, not rejected for case.
- **Directory accounts are linked by the directory's stable id** (`entryUUID` in LLDAP), stored in
  a new column `users.directory_id`, never by e-mail or uid. Username, e-mail and full name of a
  directory account are copies of the directory's uid, mail and display name, refreshed on every
  sign-in. This is how Nextcloud links LDAP users too (UUID → mapping table).
- `directory_id` and `users.id` are separate columns and are never compared. Lookups for a directory
  sign-in use only `directory_id`; local accounts have it empty, so a directory entry can never land
  on a local account.
- **A local instance admin stays alongside LDAP** as break-glass access. `hyperhq setup` suggests
  the username **`admin`**. It may use the owner's real e-mail even though the owner's directory
  account has the same e-mail (e-mails are not unique).
- **Directory accounts sign in only through the directory.** A local password never works for them
  (closes today's gap where a linked account kept its old local password).
- **A directory account whose entry is gone from LLDAP is disabled**, and its sessions end.
- No instance runs yet: no migration of real data is needed.

## Goals

- `users` gains `username` (not null, unique, lowercase) and `directory_id` (nullable, unique);
  `email` loses its unique constraint.
- Every way to create a user takes a username: `admin user-add`, the UI "Create a login for someone
  new" (Company → Members), `hyperhq setup`, and the first directory sign-in.
- Login with the username; the failed-login throttle counts per lowercased login string.
- The API's user object carries `username`; the prompt shows it.
- An instance admin can rename any local account, including their own, in the UI and with
  `admin user-rename <old> <new>`. A directory account's username follows its uid.
- Directory accounts missing from LLDAP get disabled; they come back when the entry reappears.

## Non-goals

- Profile pages.
- @mentioning people in comments (only agents are mentionable). If it comes later, it stores the
  user id and renders the full name.
- Redirects from old usernames.
- People renaming themselves (only instance admins rename).
- Linking by e-mail goes away. Linking itself stays (it guards a past regression: switching the
  auth mode must not leave people with an empty inbox): an instance admin marks a local account
  as directory (`PATCH /api/users/{id}` `{"directory": true}`, as today); from then on its local
  password no longer works, and the first directory sign-in whose uid equals its username binds
  the entry's id to it, keeping the user id (my call).

## Anti-goals

- Anything that keys data on the username or e-mail (foreign keys, file paths, audit targets).
- A directory entry gaining access to a local account, or a local password opening a directory
  account.
- Disabling everyone because the directory was unreachable or a search failed.
- Locking a person out because their uid is unusable or taken as a username.

## Username rules (my call)

- Characters `a-z`, `0-9`, `.`, `_`, `-`; starts with a letter; 1–32 characters (URL-safe).
- Input is trimmed and lowercased before validation; what is still invalid is rejected with the rule
  in the message (local accounts).
- Unique across all users, local and directory.
- A username may equal an agent name, because people are not @mentionable.

## Directory usernames (my call)

A directory account must never be locked out because of its username:

- On each sign-in the uid is lowercased. If it is a valid username and free (or already this
  account's), it becomes the username.
- Otherwise the account keeps its current username; on the first sign-in it gets the uid made valid
  (invalid characters dropped, a leading letter ensured) with `-2`, `-3`, … appended until free
  A warning naming the clash goes to the log. The person can still sign in with their uid (login
  flow step 2 finds the linked account by its id).
- An instance admin can resolve it by renaming the local account; the next sign-in picks up the uid.

## Login flow (my call)

The typed login is trimmed and lowercased.

1. A HyperHQ account with that username exists:
   - local account → its password hash is checked;
   - directory account → the directory entry with its stored `directory_id` is looked up and the
     password is checked by binding as that entry (so fallback usernames like `admin-2` work).
2. No such account, and LDAP is configured → the directory is searched by `uid_attribute`. If the
   entry's id is already linked to an account (its username differs, e.g. a fallback name), the
   person signs in to that account; otherwise the first sign-in creates one.

Consequence: while a local account `admin` exists, LLDAP's built-in `admin` cannot sign in to
HyperHQ (the login lands on the local account). Accepted: that LLDAP account administers the
directory, it is not a person working in HyperHQ. `ops/README.md` says so.

E-mail is not unique and not used for lookup; the local `admin` and the owner's LLDAP account can
both carry `simon@…`.

## LDAP

- New config fields next to `mail_attribute` / `name_attribute`: `uid_attribute` (default `uid`)
  and `id_attribute` (default `entryUUID`). The sign-in search filter becomes
  `(uid_attribute=<login>)` (no longer `(|(uid=…)(mail=…))`); searches request `id_attribute`.
- `DirUser` gains `id` (the stable id) and `username` (the uid). An entry without the id attribute
  fails the sign-in with a clear error in the log.
- **Verify first:** LLDAP declares `entryUUID` in its schema, but it is not confirmed that it is
  returned for users in search results. Check against a real LLDAP before building on it; if it is
  not returned, stop and bring it back to the owner.
- `crates/hyperhq/src/ldap.rs`'s fake server serves the id attribute so tests cover it.

## Disabling accounts missing from the directory (my call where not stated above)

- A periodic job in the front (hourly) searches the directory for each directory account's id. An
  account whose id is not found is disabled and its sessions end; an instance-audit entry records it.
- Only a successful search counts: on a connection or search error nothing changes and a warning is
  logged. If the search finds none of the directory accounts at all, nothing changes either (guards
  against a wrong base DN or an empty response) and a warning is logged.
- An account disabled this way is re-enabled when its entry is found again (job or sign-in). An
  account an admin disabled stays disabled; the two reasons are stored apart.
- A sign-in attempt for a missing entry simply fails at the directory, as today.

## Setup wizard (`crates/hyperhq/src/setup.rs`)

Step 3 "You, the admin" asks, in this order: Username `[admin]`, E-mail, Full name, password. A hint
says this is the local admin that keeps working without LDAP. `user-add` gets `--username`. The
closing screen shows `Login   admin`.

## Existing code to touch (orientation, not exhaustive)

- `crates/hyperhq/src/db/migrations/instance/`: new migration for `username`, `directory_id`, the
  disabled reason, and the indexes (dev databases may be wiped).
- `crates/hyperhq/src/auth.rs`: `User`, `add_user`, `directory_user`, `login_lookup`,
  `login_check`, `throttle_key`.
- `crates/hyperhq/src/front.rs`: `login`, `directory_login`, `create_user`, admin `add_user`, a
  rename endpoint, the periodic directory job.
- `crates/hyperhq/src/ldap.rs`: new attributes, `DirUser`, a lookup by id, the fake server.
- `crates/hyperhq/src/main.rs`, `setup.rs`: `--username`, `user-rename`, wizard.
- `web/src`: `User` type, prompt in `App.tsx`, create-login form and a rename action for instance
  admins in `views/company/Members.tsx`, login field "username" (no e-mail input mode) in
  `views/Login.tsx`.
- Docs: `docs/architecture.md`, `docs/manual.md`, `ops/README.md`, `ops/hyperhq.toml.example`.

## Left to the builder

- Branch: `feat/usernames` on top of `feat/onboarding` (PR #8), since the wizard lives there.
- Shape of the rename endpoint and where the rename action sits in the UI.
- How the periodic job batches its directory searches.
