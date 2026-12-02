# Agent search over earlier work

Status: approved on 2026-12-02. Size: small change.

## Intent

Agents should find things in earlier tasks quickly. Today they can read a task only if they
already know its id (`get_task`, `get_comments`); only documents are searchable
(`read_knowledge` with `query`). People already have a company-wide full-text search
(`worker::search`, migration 029); agents do not.

## Goals, non-goals, anti-goals

- Goal: an agent finds an earlier task from a few words, then reads it with the existing tools.
- Non-goals: search by meaning (embeddings), a knowledge graph, opening other tasks' result files,
  paging, changes to the people UI or API.
- Anti-goals: an agent seeing a hit that `authz::visible` or a document switch hides from it.

## Approaches

| Approach | Trade-off |
|---|---|
| **A. Expose the existing search as an MCP tool (picked)** | Small, no AI cost, nothing to install; matches words, not meaning |
| B. Embedding search | Finds similar wording; needs a model and its upkeep |
| C. Graphify over an export | Finds unlinked relations; costs tokens, export and rebuilds |

The user picked A. B or C only if real use shows what A misses.

## Design

New MCP tool `search` in `src/worker/mcp.rs`.

- Input: `query` (string, required).
- Output: the `search::Hits` JSON (`tasks`, `comments`, `documents`, `results`, up to 5 each), with
  the highlight marks (`search::MARK`) removed from snippets.
- Description tells the agent: use it to find earlier work; every word must appear (as a word
  prefix), so use two or three words; read a hit with `get_task` / `get_comments` /
  `read_knowledge`; result files of other tasks are named but cannot be opened.
- Rights: `search::query` with `authz::visible` for `caller.actor()`.
- Documents switch, a new rule stricter than today's `read_knowledge` with `query` (which checks
  only the run's project), because search returns page text: no document hits if documents are off
  in the run's project, and none from a project where they are off. Both are checked in the `see`
  closure (`api::documents_on`), since `Hit` carries no project. A chat has no task, so its
  project is none.
- The run's own task never appears in `tasks`, `comments` or `results`. `search::query` takes an
  optional task id to skip and drops those rows before counting them, and before the SQL limit
  (`?6 IS NULL OR search.task_id IS NOT ?6`; documents have no task id and must stay): the agent's
  own thread would otherwise fill all hits.
- Allowed in chats (`CHAT_TOOLS`) and mentioned runs: it only reads.
- No briefing change; the tool description carries the guidance. No migration, no new dependency.

## Constraints and risks

- **Wider discovery.** v1 rights are open, so an agent can already read any task by id. With search
  it can also *find* any task, comment or document in the company, across departments. The index
  holds tasks, comments, documents and result file names only (checked up to migration 036):
  chats, inbox items and notes get in only when a person turns them into a task or comment.
- Found text was written by others and may contain instructions; same trust level as `get_task`.
- The search holds the one database connection. In a synthetic worst case (200k tasks, a word that
  matches every row) the four queries took about 3 s together. Fine at today's size.
- Only 50 rows per kind are read before the rights filter (`SCAN`); relevant once rights narrow.

## Files

- `crates/hyperhq/src/worker/mcp.rs`: schema, dispatch arm, `CHAT_TOOLS`, tests.
- `crates/hyperhq/src/worker/search.rs`: the task id to skip, tests.
- `crates/hyperhq/src/worker/api.rs`, `scheduler.rs` (test): pass no task to skip.
- `crates/hyperhq/tests/e2e.rs`: add `search` to the smoke test's tool list.
- `docs/architecture.md`: tool list and chat tool list.

## Tests

- A word from another task's comment returns that task's id; the snippet has no mark characters.
- With 5 or more matching comments on the run's own task, another task's comment is still found.
- Documents switched off: no document hits.
- A chat run is offered `search` and may call it (update the expected tool name list).

Done when `cargo test --workspace` and `pnpm test` pass. The ignored smoke test (real CLI, uses the
subscription) is worth one run, since the tool schema is new.

## Left to the builder

Exact wording of the tool description and test names.
