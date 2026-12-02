# A comment reopens a done task

Date: 2026-12-02

## Intent

Following up on finished work should take one step: write a comment. Today comments on `done`
tasks wake nobody, so a person has to comment and then set the status to `open` by hand.

## Approaches

1. **Every comment by a person reopens the task** (chosen). Nothing to remember. A "thanks" also
   starts a run and uses quota; accepted.
2. Only a comment with `@name` reopens. Cheaper, but easy to forget.

For handing a done task to a mentioned agent:

1. A mention always assigns the task to the mentioned agent. Simple, but even a question moves it.
2. **The mentioned agent decides with a tool** (chosen).
3. The mentioned agent gets working rights as a guest. Bigger permission change, and two agents can
   get in each other's way.

## Behaviour

A comment on a `done` task sets it to `open` and wakes the assignee when all of this holds:

- the author is a person (web or Telegram reply), not an agent, service key or the system
- the task is assigned to an agent
- the comment is meant for the assignee: it does not name only other agents
- it does not answer a question a reviewer or department lead asked

Otherwise the task stays `done`. `cancelled` tasks never reopen.

The last three conditions are implementation calls, not requested: without them a task would turn
`open` with nobody starting on it.

## Mentioning another agent on a done task

A person's `@name` on a `done` task wakes that agent (today it wakes nobody). The agent decides:

- **Answer only:** it comments or reports, as a mentioned agent does today. The task stays `done`.
- **Take over:** it calls the new MCP tool `take_over`. It becomes the assignee, the task turns
  `open`, and a new `assignment` run starts with the usual working rights.

Rules for `take_over` (no arguments, always the run's own task):

- offered only to a mention run on a `done` task; refused otherwise
- the mention run itself gains no further rights and should end after the call
- with several mentioned agents the first call wins; later ones are refused because the task is no
  longer `done`
- agent comments still wake nobody on `done` tasks, so only a person can open this door
- accepted gap: `mention_retry` does not say whether a person or an
  agent mentioned, so a retry left over from an agent's mention would pass the same checks

The agent learns about it from the tool's description and a briefing note for this kind of run.

Tool description:

> take_over: Make this finished task yours and reopen it. Only when the person who mentioned you
> asks for further work you should do; to answer a question, just reply. You get a new run with
> working rights; end this one after the call.

Briefing note (new `trigger_note` arm for a mention on a `done` task):

> # Your part
>
> A person mentioned you on a finished task. Read the latest comment. If it only needs an answer,
> reply and leave the task as it is. If it asks you to do more work on this task, call take_over,
> then end this run without doing the work here.

Open tasks are unchanged: a mentioned agent only answers there (implementation call).

## How

- `comment_via` (`crates/hyperhq/src/worker/api.rs`): set the status with `store::set_task_status`
  in the same transaction as the comment, then continue into the existing wake rules. The run gate
  rejects runs on `done` tasks, so the status must change first.
- The run gate (`not_runnable`) must also let a `mention` run (and its retry) start on a `done`
  task. Starting it leaves the status alone.
- `take_over` lives in `crates/hyperhq/src/worker/mcp.rs`: tool definition, offered-tools filter,
  handler. The offered-tools filter only knows the caller today, so the caller also needs to know
  that its task is `done`. The handler does what a person reassigning and reopening the task does, without stopping the
  calling run.
- Trigger stays `comment`: its briefing note already points the agent at the latest comment.
- Permission is unchanged: commenting already needs `WriteTasks`, as does changing the status.
- Plan decisions write their comment on another path and are not affected.

## Also update

- `web/src/views/Task.tsx`: composer hints for `done` with an agent (a comment reopens it, `@name`
  asks that agent), `done` without one (only `@name` wakes) and `cancelled` (wakes nobody)
- `docs/manual.md`: "Comments on `done` or `cancelled` tasks wake nobody.", and the line saying a
  mentioned agent cannot change the task
- `crates/hyperhq/src/telegram.rs` and `docs/telegram-chat.md`: "an answer wakes nobody" is no
  longer true. Free text still skips finished tasks; only an explicit reply reopens one.

## Consequences

- The review gate applies again: the agent's next `done` may become `in_review`.
- Sub-tasks and dependents that already moved on are not rolled back.
- A person's mention still queued when its task gets done now runs (it was dropped before).
- After a takeover the previous assignee, agent or person, is no longer assigned.
- The new `assignment` run waits for the mention run to end while `limits.per_agent` is 1 (the
  default). With a higher limit they can overlap, as a comment on a running task already can today.

## Tests

- Person comments on a `done` task with an agent: status `open`, exactly one `comment` run.
- Agent comment, `cancelled` task, task without an agent: no change.
- Mention of only another agent: task stays `done`, one `mention` run that actually starts.
- `take_over`: reassigns, opens, queues one `assignment` run; refused on a second call, on an open
  task and in a non-mention run.

## Non-goals

No setting to switch this off, no time or mail based wake-up.
