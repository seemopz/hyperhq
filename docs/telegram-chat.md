# Two-way Telegram

Status: implemented (slices 1 to 5), designed 2026-11-17. Slice 1 is replying to notifications,
slice 2 deciding approvals, plans and mail drafts with buttons, slice 3 the same buttons for gate
requests, agent changes and delivery reviews, slice 4 answering an open question without a reply,
slice 5 chatting with an agent; what is left is listed at the end.

## Why

Telegram notifications are one-way today (`src/notify.rs`): a person reads "Agent asks: which
disk?" on the phone and then has to open the UI to answer. People should be able to reply to the
notification in Telegram and have that count as if they had typed it in the UI.

## Goals (slice 1)

- A person links their Telegram account to their HyperHQ account with a verified, one-time
  deep link.
- A Telegram **reply** to any notification that belongs to a task becomes a comment on that task,
  written as that person. A comment from a person already answers the agent's open `ask_human`
  question and wakes it (`api::comment_as`), so this covers answering questions.
- Works on instances without a public URL (Tailscale-only).

## Non-goals (slice 1)

- Deciding approvals, plans, mails or gate requests from Telegram. A reply to such a notification
  is posted as a comment, and the bot says plainly that it did not decide anything. (Slice 2 adds
  buttons for approvals, plans and mails, below.)
- Free messages without a reply, chats with agents, group chats, several bots per instance.
- Anti-goal: a Telegram message must never act as anyone other than the verified owner of that
  Telegram account, and must never get more rights than that person has in the UI.

## Approaches considered

| Approach | Trade-off | Decision |
|---|---|---|
| **Front long-polls `getUpdates`** | One loop in the front, which already holds the token and people's channels. Needs no public URL. Only one process per bot token may poll. | **Picked** |
| Webhook (`setWebhook`) | Telegram calls the instance; needs a public HTTPS URL, which Tailscale-only instances lack. | Rejected |
| The company worker owns the bot | The token and `user_channels` live in the front's `instance.db`; the worker would need both. | Rejected |

Linking a Telegram account, two options:

| Option | Decision |
|---|---|
| **Deep-link button**: the UI opens `https://t.me/<bot>?start=<one-time code>`; the bot receives `/start <code>` and stores the chat as verified. Replaces typing the chat id. | **Picked** |
| Keep the typed chat id, plus send a code to the bot once before replies are accepted. | Rejected: two steps for people. |

Mapping a reply to its task: the front records every Telegram message it sends
(`telegram_sent`). Parsing the task id out of the replied-to text was rejected because the link is
only in the text when `public_url` is set.

## Design

### Linking

1. `POST /api/me/channels/telegram/link` (logged in, `csrf_ok`) needs the bot to be set up. It
   makes a random code (at least 128 bits, URL-safe, no longer than Telegram's 64-character
   `start` limit). It keeps the code in memory in the front for 10 minutes, one per person (a new
   one replaces the old), and answers `{url: "https://t.me/<bot_username>?start=<code>"}`. The bot
   username comes from `getMe`, cached until the token changes.
2. The bot receives `/start <code>` in a **private** chat. If the code is valid, it is used up and
   the front:
   - writes the person's `telegram` channel as `{"kind":"telegram","chat_id":"<chat.id>","verified":true}`,
     enabled;
   - removes the `telegram` channel of every other person with the same chat id (one Telegram
     account belongs to one person; last link wins);
   - writes `instance_audit` `telegram.link` (actor and target: the person; detail `{}`);
   - answers in the chat: "Linked to <username>. Reply to a notification to comment on its task."
   An unknown or expired code gets "This link has expired. Open HyperHQ and connect again."
   `/start` without a code gets the same help text. A person who may not sign in (disabled,
   missing in the directory) gets "Your HyperHQ account is switched off, so this chat can't be
   linked."; a database error gets "Something went wrong in HyperHQ. Try again later." Both keep
   the code for another try within its 10 minutes.
3. `Channel::Telegram` gains `#[serde(default)] verified: bool`. Rows saved before this change
   have `false` and keep receiving notifications. The UI tells those people to connect again
   before replies work.
4. `PUT /api/me/channels/telegram` no longer takes a chat id from the client. For telegram it
   only switches `enabled` on an existing row and keeps the stored config, so nobody can set
   `verified` or another person's chat id. `DELETE` stays as it is, plus `instance_audit`
   `telegram.unlink`.

### Sending

`Notifier::send` for Telegram reads `result.message_id` from the `sendMessage` answer.
`deliver` records `(bot_id, chat_id, message_id) → (company, task_id, kind, user_id, sent_ms)` in
`telegram_sent` (instance migration `011_telegram_sent.sql`). `bot_id` is the token's part before
`:`, because message ids start over when the token is changed to a different bot. Rows older than
30 days are deleted on insert. (The snapshot loop opens the database read-only, so it can't do
this.) Test messages (`/test`) call `send` directly and are not recorded; a reply to one gets
"You can't reply to this message." Items without a task (system notices) are recorded too and
get the same answer.

### Receiving (the poll loop)

A front background loop:

- Reads the current token (`Notifier::now()`), so a token changed on the System page applies
  without a restart. With no token it sleeps 30 s and tries again.
- `getUpdates?offset=<next>&timeout=25&allowed_updates=["message"]`, with a per-request timeout
  above 25 s; the shared client's 15 s timeout does not fit. On an error it logs without the URL
  (it carries the token) and backs off 5 s → 60 s. `409 Conflict` (another poller or a webhook)
  is logged once as a warning with that cause.
- Stores the next `offset` per bot in `telegram_poll` (instance database) before an update is
  handled, and starts from it after a restart (0 for a bot never polled). If the front crashes
  while handling an update, that update is skipped rather than handled twice.

For each `message`:

1. Ignore it unless `chat.type == "private"` and `from.id == chat.id`.
2. `/start …` → linking, above.
3. Find the person: the `user_channels` row of kind `telegram` with this `chat_id` and
   `verified = true` (switched off or not: "off" stops notifications only), whose account is active (not disabled, not missing in the directory: the
   same rule as for sessions). No such row → "This chat is not linked. Connect Telegram under
   Notifications in HyperHQ."
4. `/chat` and `/stop`, also as a reply → slice 5. Otherwise no `reply_to_message` → slices 4 and 5,
   below.
5. Look up `telegram_sent` by `(chat.id, reply_to_message.message_id)`. Not found, sent to a
   different person, or without a task → "You can't reply to this message."
6. Empty text (a photo or sticker without a caption) → "Only text replies are posted."
7. `POST /tasks/{task_id}/comments {"body": text}` to the company worker **as that person**:
   `identity_headers(Caller::User(user))`, plus `x-hyperhq-via: telegram`. The worker checks rights
   and writes the comment, the audit entry and the wake exactly as for the UI.
8. The bot answers in the chat with a reply to the person's message:
   - 201 → "Posted as a comment." A comment does what it does in the UI. It also answers every
     open `ask_human` question on the task, which the user agreed to on purpose. When that
     happened, the bot adds "This answered the agent's open question." The worker reports it in
     the comment answer (`answered: true`). On a done or cancelled task the comment is saved and
     nobody is woken, also as in the UI. When the original notification's kind asks for a
     decision (`approval`, `plan`, `mail`, `delivery_review`, `agent_change`, `gate`), the bot adds "This
     did not decide it; open HyperHQ to decide: <link>" (link when `public_url` is set).
   - 403/404 → "You can't comment on this task."
   - Any other answer → a short error, logged on the server.

### Audit

- Instance: `telegram.link`, `telegram.unlink`.
- Company: the worker's existing `comment.create` entry. When the trusted front sends
  `x-hyperhq-via: telegram`, its detail adds `"via": "telegram"`. The worker trusts this header
  only on a request that carries a valid `x-hyperhq-front` secret. `proxy` builds headers from
  scratch, so a browser can't send it.

### Security summary

- Spoofing: Telegram authenticates `from.id`; only private chats with a verified link count. The
  link is proved by a code that only the logged-in person could get.
- Replay: `update_id` and the stored offset. No duplicate after a crash; at worst one update is
  skipped.
- Rights: unchanged. Every action goes through the worker as the person, and Telegram adds no
  rights.
- Which actions: only "comment on a task" in slice 1.
- Directory (LDAP) people: before posting, the front reads the person's entry again by its stable
  id with the service account (`ldap::lookup`, 10 s timeout) and updates the account as a sign-in
  would (`auth::directory_user`). With `[ldap]` group mappings it compares the role with the
  worker's `GET /members` and pushes `/members/{id}/sync` before the comment when it differs (in
  the same per-person order as sign-in pushes). When that push fails or the worker does not answer
  within 30 s, nothing is posted ("Something went wrong in HyperHQ. Try again later."), so the old
  role never acts. An entry that is gone gets "The directory no
  longer lists your account, so nothing was posted."; directory trouble changes nothing and the
  comment goes ahead, as for the hourly presence job.
- A password change (own or reset by the Owner) removes the person's Telegram link
  (`telegram.unlink`) and drops their pending link codes, like the other sessions.
- A worker that does not answer within 30 s may still write the comment, so the bot says "HyperHQ
  did not answer in time. The comment may still appear on the task; check there before you send it
  again." A refused connection gets "Could not post the comment. Try again later."
- A database error while finding the person or the replied-to message gets "Something went wrong
  in HyperHQ. Try again later.", never "not linked" or "can't reply".
- Secrets: the token is never logged (`without_url`), never put in files by tests. Tests use a
  mock Telegram API (`telegram_api` base URL, as in `notifier_for_tests`).

### UI (`web/src/views/Notifications.tsx`)

The Telegram pane drops the chat-id field. Its states:
- Not linked: a **Connect Telegram** button opens the deep link in a new tab and polls
  `/api/me/channels` until the channel appears.
- Linked and verified: "Connected", plus the on/off toggle, **Test** and **Remove**.
- Linked but unverified (old row): notifications still work; a note and **Connect again** for
  replies.

### Docs

`docs/manual.md`: connecting Telegram, replying, the one-poller-per-token rule (no webhook may be
set on the bot). `docs/architecture.md`: the new background loop, the `telegram_sent` table,
`x-hyperhq-via`, §8.1.

## Slice 2: deciding with buttons

- The worker's notification names what it is about: `notifications.ref_id` (company migration
  `032_notification_ref.sql`) holds the approval, plan or mail id, set by `store::upsert_inbox_ref`
  where the agent files it (`mcp.rs`). The hour's repeat window is per item, so a second approval
  on the same task is sent too. A day-old escalation to the admins names the oldest open one.
- The front sends a notification of kind `approval`, `plan` or `mail` that has an id with two
  inline buttons (Allow/Deny, Approve/Reject, Send/Discard, as in the inbox), only to a verified
  chat. `callback_data` is just `y` or `n`; the id goes into `telegram_sent.ref_id` (instance
  migration `012_telegram_sent_ref.sql`), never into the button. `ref_id` is not part of the
  signed webhook body.
- The poll asks for `callback_query` updates too. Every press is answered with
  `answerCallbackQuery` first (it ends the button's progress bar), refused or not. Then, like a
  reply: private chat with `from.id == chat.id`, the linked person, the pressed message looked up
  in `telegram_sent` by (bot, chat, message, person) with a `ref_id`, the directory re-check, and
  `POST /{approvals|plans|mails}/{id}/decide` with `{allow}`, `{approve}` or `{send}` as that
  person. The worker checks rights and audits exactly as for the UI.
- The bot answers on the notification: "Allowed." (and so on) or "This was already decided."
  remove the buttons (`editMessageReplyMarkup` with an empty keyboard). A refusal (403/404), any
  other 400 ("Not decided: …"), a mail that failed to send (it goes back to a draft) and errors
  keep them. A worker that does not answer within 60 s (sending a mail may take the 30 s SMTP
  timeout) gets "It may still be decided; check in HyperHQ before you press again."
- An approval whose input was cut to 300 characters in the message gets no buttons: Allow must not
  cover a part the person never saw. A plan's message shows its summary and step count, a mail's
  its recipients and subject, not the steps or the body; the link opens them in full.
- Not included: a reason for a decision cannot be given from Telegram.

## Slice 3: buttons for gate requests, agent changes and delivery reviews

- `BUTTONS` names each kind's decide route with the item id in it, so a delivery review can use
  `POST /tasks/{id}/release`. The other two use `/gate-requests/{id}/decide` (`{approve}`) and
  `/proposals/{id}/decide` (`{apply}`). Labels as in the inbox: Approve/Deny, Apply/Reject,
  Let through/Reject.
- The worker sets the id where the item is filed: the gate request id (`request_approval`), the
  proposal id (`propose_agent_change`), and for a delivery review the held task's id, also on the
  per-approver notice (`store::notify_user_ref`) and on the day-old escalation.
- A gate request's buttons are offered before the gate says whether HyperHQ may decide it
  (`decidable` is learnt from the gate's answer later). A press on one that the gate decides itself
  answers "Not decided: this request is decided at the gate itself." and keeps the buttons.
- An agent change gets buttons only when it gives the agent nothing it lacks now
  (`agents::grants_beyond` against its current AGENT.md: no new right, secret, host, connector or
  skill, no more budget or limits, the same model, role, manager and question mode). The message
  shows only the proposer's reason, and Apply must not cover a widening nobody saw. A proposed
  new agent, or an agent without a stored AGENT.md, never gets buttons.
- The worker's "already decided" refusals of all three say "already decided", so the buttons go:
  the gate route now tells a decided request from one the gate decides itself, and `release`
  says "this task was already decided or never waited for approval".

## Slice 4: messages without a reply

A message that is not a reply answers the person's one open question, unless a chat with an agent
is open (slice 5). With several, the bot asks
which one is meant.

- **Which questions count** (`telegram::asked`): open `question` items of the worker's `GET /inbox`
  (read as the person, after the directory re-check) whose question went to this chat: a
  `telegram_sent` row of this bot, chat and person for the task, sent after the question was first
  asked. The inbox alone would not do, since every member sees the questions asked of others.
  Questions on done or cancelled tasks don't count (finishing a task leaves its question open, and
  unaddressed text must not reopen finished work; an explicit reply does reopen a done task).
- **One:** the text is posted as a reply would post it. The bot also names the question and its
  task, since the person did not pick it.
- **Several**, or one whose latest wording never reached the chat (a repeat within the hour is not
  sent), or one that came only after the message was written (its `date`; Telegram keeps messages
  for a day while HyperHQ is down): nothing is posted. The bot answers on the person's message with the newest eight
  questions and a numbered button each. Older ones are answered with a reply.
- **A press** on such a button carries `q:<inbox id>:<updated_ms>` (at most 64 bytes). Telegram
  sends the person's message along (`reply_to_message`), so HyperHQ doesn't keep it; only a message
  from the person counts, never the bot's own text. The button data is not trusted: the question is
  looked up again as above. An answered or reworded one posts nothing ("That question was answered
  or has changed…"). The buttons go after a post, for a stale question and when the person's
  message is gone; after other errors they stay.
- **None:** "You have no open question here. Reply to a notification to comment on its task, or
  start a chat with an agent: /chat."
- A command (one word such as `/help`, also `/help me` or `/help@bot`) is never posted, so a typo
  can't answer a question. `/dev/sda1` is not a command. To answer with a text like a command,
  reply to the question. A message without text or caption is not posted either.
- Trouble reading the questions gets "Something went wrong in HyperHQ. Try again later.", never
  "no open question". Reading them all takes at most 30 s.
- Considered: sending each open question again, to be replied to (no new button, but the person
  types the answer twice), and a worker route listing a person's questions (it would also count
  ones that never reached this chat).

## Slice 5: chat with an agent

Approved 2026-11-29. A person talks to an agent from Telegram, with the rights, limits and history
of a chat in HyperHQ. Not included: `/task`, group chats, formatted answers.

### Approaches

| Approach | Trade-off | Decision |
|---|---|---|
| **The front reads `GET /chats/{id}` as the person** every 2 s while a chat is followed | Nothing changes in the worker, and lost access stops the answers at the next read. It polls while the chat's process runs. | **Picked** |
| The worker sends answers through the notification outbox | It already retries, but it only looks every 5 s, and answers would need exceptions to its repeat window and to e-mail and push. | Rejected |

### Commands and messages

- `/chat` lists the agents as buttons (`c:<agent id>`), `/chat nova` starts at once, `/stop` ends.
  The list holds the agents of `GET /agents` that are not paused and are nobody else's personal
  agent. A press looks the agent up in it again, and the worker checks the rights
  (`POST /chats`). Both commands work in any case, also as `/chat@bot` and `/chat @nova`.
- `/chat` with an agent always starts a new HyperHQ chat. Once that worked, it replaces the open
  one, which is closed (`POST /chats/{id}/close`).
- A message written before the person could know that a `/chat` (or an agent button) started no
  chat was meant for that agent. So after a failed start, and after the list of agents, a message
  without a reply is refused if its `date` is not more than 2 s after the bot's answer ("Your last
  /chat had not started a chat…"). It goes neither to the chat that is still open nor to an open
  question. The time is kept in memory and dropped once a chat starts. Telegram's `date` is compared
  with the host's clock, so that must be right (NTP).
- While a chat is open, a message without a reply goes to the agent (`POST /chats/{id}/messages`,
  after the directory re-check), even when a question is open. So does a reply to one of the
  open chat's answers; a reply to an older chat's answer is refused. Replies to notifications
  still go to their task. `/chat` and `/stop` work as a reply too. Other commands are never sent
  to the agent.
- The bot stays silent when the message was accepted. A refusal (paused agent, budget used up, no
  free chat slot or credential) is passed on as "Not delivered: …". The worker saves a message
  before it starts the process, so after a failed start (500) or a lost connection the agent may
  still see it with the next one. After a timeout it may still arrive, since the request goes on
  in its own task: dropping it would close the connection and stop the worker halfway. In these
  cases the bot says to check the chat in HyperHQ. HyperHQ does not send it again. As with comments, an update
  that was being handled when the front crashed is handled once more.
- A chat stays open until `/stop`, another `/chat` or the end of the Telegram link (removed,
  connected again or a password change), also across restarts. It never ends by itself: the next
  message would otherwise answer an open question. The worker still ends the process after a quiet
  spell; the next message starts one with the history.
- `/stop` forgets the chat first and then closes it. An answer that comes later is only in
  HyperHQ.

### Answers

- `telegram_chats` (instance migration `013_telegram_chats.sql`) holds one row per person: the bot,
  the Telegram chat, company, HyperHQ chat and agent name, plus `follow_ms` (when the last message
  was sent, 0: not followed) and `last_id` (the last answer passed on). Message ids are UUIDv7, so
  a later answer has a greater id.
- `follow_ms` is set before a message is posted, so no answer is missed, and put back to its
  value from just before when the worker refuses it. If the chat is no longer open by then
  (unlinked during the directory check), nothing is posted.
- When the chat was not followed, `last_id` first moves to the newest answer. Answers from that
  time (to messages written in HyperHQ) stay there: they would look like answers to the new
  message. If the chat can't be read, nothing is posted.
- `relay_loop` (2 s) follows the chat until its process has ended, not just until the first
  answer: several messages can get one answer or several. Meanwhile, it also passes on answers to
  what the person writes in the same chat in HyperHQ.
- A closed chat may still finish its answer (30 s), so the loop follows it for another 60 s. If
  the last message is then still the person's, the bot says the agent stopped without answering.
  Following ends only if no newer message was sent meanwhile (`follow_ms` is unchanged).
- Each round checks that the chat is still linked to the person. After the read and before
  sending, it checks that the HyperHQ chat is still the open one and no newer message was sent.
  Following ends when the link is gone or the worker answers 403 or 404. Each chat is handled on
  its own, so trouble or a panic in one does not stop the others; trouble is logged once.
- An answer is sent as plain text, starting with the agent's name and split at 4000 bytes
  (Telegram takes 4096 characters), at a line break where possible. Each round sends one part per
  chat. `telegram_sent` records it as kind `chat`, with the HyperHQ chat as `ref_id`, so replies
  find it.
- `last_id` moves on after the last part. After a network error, 429 (`retry_after`) or 5xx, the
  part is tried again with a growing pause (up to 60 s). The parts already sent are kept in
  memory, so only a restart, or a lost answer from Telegram, sends one twice. A 400 or 403 from
  Telegram is logged and the part is skipped, so one bad message can't block the rest.

## Slice 6: answering a question with a button

- A question asked with options carries `<inbox id>:<updated_ms>` as `ref_id` (the same token as in
  slice 4). The inbox id alone would not do: a question asked again on the task keeps its inbox row,
  and an old button would answer the new question.
- The worker sends the options along (`notify::pending` joins `inbox.choices`, only while that
  wording is open). The front adds one button per option, with `o:<index>` as data. A text too long
  for the message gets no buttons.
- A press looks up `telegram_sent`, then the open questions as in slice 4, and comments
  "Answer: <label>" as the person. The label comes from the worker, never from the button.

## Later slices (into `TODO.md`)

1. ~~Buttons for gate requests, agent changes and delivery reviews.~~ Slice 3.
2. ~~Messages without a reply: answer the person's single open question, or ask which one.~~
   Slice 4.
3. ~~Chat with an agent from Telegram (`chat_send`), one chat per Telegram conversation.~~ Slice 5.
4. ~~Persisting the poll offset.~~ `telegram_poll`, migration 014.
