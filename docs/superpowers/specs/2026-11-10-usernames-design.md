# Usernames

## Intent

Today a person in HyperHQ has an e-mail (the login) and a name (free text, shown everywhere).
LLDAP, which HyperHQ signs in against, knows three things per person: uid, mail and display name.
The owner wants HyperHQ to have the same three:

- **username**: lowercase, unique, what people work with (top of the UI, profile URLs, login);
- **e-mail**: login and notifications;
- **full name**: cosmetic only, used wherever a person is shown or marked.

Decided with the owner:

- The shell prompt at the top of the UI (`web/src/App.tsx`, today `{user.name}@hyperhq`) shows the
  **username**: `simon@hyperhq`.
- Everywhere else a person is displayed (comments, chat, assignee, members, audit log) shows the
  **full name**. This is what the UI does today with `name`; it stays.
- Future profile links carry the **username** in the URL (e.g. `/people/simon`). There are no
  profile pages yet; this only means usernames must be URL-safe.
- **Login accepts username or e-mail**, for local and LDAP accounts alike.
- **References use the internal user id** (UUID v7, `users.id`), never the username. So a username
  **can change** without breaking members, comments, assignments or audit entries. A changed
  username only breaks old profile URLs, which is accepted (no profile pages yet).
- With LDAP: uid → username, mail → e-mail, display name → full name.
- `hyperhq setup` (PR #8, `feat/onboarding`) asks for username, e-mail, full name, and suggests
  **`admin`** as the username.
- A **local instance admin stays alongside LDAP** as break-glass access when the directory is down
  or misconfigured. An LDAP entry whose uid equals a local username (e.g. `admin`) must never sign
  in as, or take over, that local account.
- Usernames are always lowercase: input is **converted** to lowercase, not rejected for case.
- No instance runs yet: no data migration of real users is needed.

## Goals

- `users` has a `username` column: not null, unique, lowercase.
- Every way to create a user takes a username: `admin user-add`, the UI "Create a login for
  someone new" (Company → Members), `hyperhq setup`, and the LDAP first sign-in.
- Login with username or e-mail; one failed-login throttle per person however they typed it.
- The API's user object carries `username`; the prompt shows it.
- An instance admin can change a local user's username; an LDAP user's username follows the
  directory's uid on each sign-in.

## Non-goals

- Profile pages.
- @mentioning people in comments (today only agents are mentionable). If that comes later, it
  stores the user id and renders the full name.
- Redirects from old usernames.
- Letting people change their own username.

## Anti-goals

- Anything that keys data on the username (foreign keys, file paths, audit targets). It is a label.
- A directory entry gaining access to a local account because names or e-mails match.

## Rules for a username (my call)

- Characters `a-z`, `0-9`, `.`, `_`, `-`; starts with a letter; 1–32 characters. Never contains
  `@`, so a login string is unambiguous: contains `@` → e-mail, else → username.
- Input is trimmed and lowercased before validation; what is still invalid is rejected with the
  rule in the message.
- Unique across all users, local and directory.
- Agent names share the `a-z0-9-` alphabet; a username may equal an agent name, because people are
  not @mentionable (see non-goals).

## LDAP

- New config field `uid_attribute` (default `uid`) next to `mail_attribute` and `name_attribute`;
  the search filter uses it instead of the hard-coded `uid`.
- `DirUser` gains `username` (the uid, lowercased).
- Linking a directory sign-in to a user stays as today: by e-mail, and only to a user that is
  marked `directory` (created by a directory sign-in, or linked by an instance admin). On each
  sign-in the linked user's username and full name are updated from the directory.
- First directory sign-in creates the user with the directory uid as username. If that username is
  taken by another user (e.g. the local `admin`), the sign-in is refused with a warning in the log
  naming the clash; an instance admin resolves it by renaming one side.
- Login string without `@`: the local lookup matches only local (non-directory) users by username;
  the LDAP attempt searches by uid as today. A local `admin` and an LDAP uid `admin` therefore
  cannot reach each other's account.

## Setup wizard (`crates/hyperhq/src/setup.rs`)

Step 3 "You, the admin" asks, in this order: Username `[admin]`, E-mail, Full name, password.
`user-add` gets `--username`. The closing screen shows `Login   admin (or <e-mail>)`.

## Existing code to touch (orientation, not exhaustive)

- `crates/hyperhq/src/db/migrations/instance/`: a new migration adding the column and a unique
  index (no real data exists; dev databases may be wiped).
- `crates/hyperhq/src/auth.rs`: `User`, `add_user`, `directory_user`, `login_lookup`.
- `crates/hyperhq/src/front.rs`: `login`, `create_user`, admin `add_user`, a rename endpoint.
- `crates/hyperhq/src/ldap.rs`: `uid_attribute`, `DirUser.username`.
- `crates/hyperhq/src/main.rs`, `setup.rs`: CLI flags and wizard.
- `web/src`: `User` type, prompt in `App.tsx`, create-login form in `views/company/Members.tsx`,
  a rename action for instance admins, login label "username or e-mail".
- Docs: `docs/architecture.md`, `ops/README.md`, `ops/hyperhq.toml.example`, `docs/manual.md`.

## Left to the builder

- Branch: build on `feat/onboarding` (PR #8), since the wizard lives there.
- Shape of the rename endpoint and where the rename action sits in the UI.
- Whether the throttle key uses the resolved user id or the normalized login string, as long as
  username and e-mail of one person share one count.
