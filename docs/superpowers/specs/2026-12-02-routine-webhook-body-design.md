# Routine webhook: pass the request body to the task

Approved 2026-12-02. Idea taken from n8n, where the trigger hands its data to the agent.

## Why

`POST /hooks/{routine}` drops the request body, so every firing creates the same task. A
monitoring alert, a form or a repository event should start an agent that already knows what
happened.

## Goals

- A routine can opt in to receive the webhook's body in the task it creates.
- Nothing changes for existing routines.

## Non-goals

- Other ways to authenticate a sender (HMAC signatures, token in the URL).
- Templating or picking fields from the body.
- Storing the body as a file or document.
- Changing the rate limit of one firing per minute.

## Approaches

| Approach | Trade-off |
|---|---|
| **A: append to the task description** (chosen) | Small, no new storage. |
| B: first comment on the task | Can drop out of the briefing, which only carries the last 10 comments. |
| C: file or document | Handles large data, much more code. |

## Behaviour

- Routine field `pass_body` (boolean, off by default), a checkbox in the routine form.
- Off: the body is ignored whatever its size, as today.
- On:
  - Body up to 16 KB (16384 bytes) of UTF-8 text. Larger: 413. Not UTF-8: 400. A rejected call
    fires nothing and does not use up the minute's slot.
  - Empty body: the task looks as it does today.
  - Otherwise the description gets a section after the routine's own text, saying that an outside
    system sent it and that it is data, not instructions, with the body in a code fence that the
    body cannot close.
  - Firing skipped by the overlap rule: the same section goes into the "skipped" comment on the
    open task, so the data is not lost.
- Only webhook firings carry data; cron and "run now" are unchanged.
- The body is not written to the audit log or the server log.
- The token is checked before anything about the body is answered.

## Risks

Whoever holds the token puts text into an agent's prompt. The label lowers the risk of prompt
injection, it does not remove it; this is why the field is opt-in. The briefing gives the
description about half of 32 KB, so a large body can be cut there; the agent is told and reads
the task with `get_task`.

## Left to the builder

Names, wording of the section, how the front hands an oversized body to the worker.
