# Agent Task Search Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Agents find earlier work with a new MCP tool `search` over the existing full-text index.

**Architecture:** `search::query` learns to skip one task. A `search` arm in the MCP dispatcher
calls it with the agent's rights, adds the document switch, and strips the highlight marks.

**Tech Stack:** Rust, rusqlite (SQLite FTS5), axum. No UI change.

**Spec:** `docs/superpowers/specs/2026-12-02-agent-task-search-design.md`

## Global Constraints

- No migration, no new dependency, no change to the people UI or API behaviour.
- Never return a hit that `authz::visible` or a document switch hides from the agent.
- Work in a worktree on branch `feat/agent-search` cut from `main`: the main checkout is shared with
  other sessions. The spec and this plan are untracked there, so copy both into the worktree.
- Cargo is not on PATH: `export PATH="$HOME/.cargo/bin:$PATH"` first. Always test with `--workspace`.
- Commits are `type(scope): what`, no Co-Authored-By. Never edit `CHANGELOG.md` or versions.
- Ask before push, merge, or installing anything (including `pnpm install` in a fresh worktree).

## Review Focus

- A query with no letter or digit (`!!!`): empty hits, not an error. (Task 2, test 1)
- A missing or blank `query`: a readable tool error. (Task 2, test 1)
- A chat run has no task: nothing is skipped and the company document switch applies. (Task 2, test 3)
- Documents off in one project only: that project's pages vanish, company pages stay. (Task 2, test 2)
- The run's own thread holds more than `SCAN` matches: other tasks are still found. (Task 1)

---

### Task 1: `search::query` can skip a task

**Files:**
- Modify: `crates/hyperhq/src/worker/search.rs` (`query` and its tests)
- Modify: `crates/hyperhq/src/worker/api.rs` (handler `search`), `crates/hyperhq/src/worker/scheduler.rs` (the one test that calls `search::query`)

**Interfaces:**
- Produces: `pub fn query(c: &Connection, q: &str, skip: Option<&str>, see: impl Fn(&Object) -> bool) -> anyhow::Result<Hits>`

- [ ] **Step 1: Write the failing test** in the `tests` module of `search.rs`

```rust
#[test]
fn a_skipped_task_takes_no_slot() {
    let c = db();
    task(&c, "own", None, "zebra own", "");
    task(&c, "other", None, "another", "");
    let comment = |id: &str, task: &str, body: &str| {
        c.execute(
            "INSERT INTO comments(id, task_id, author_kind, body, created_ms) VALUES(?1, ?2, 'human', ?3, 0)",
            params![id, task, body],
        )
        .unwrap();
    };
    // More than SCAN, all ranked above the other task's: skipping must happen before the SQL limit.
    for i in 0..SCAN {
        comment(&format!("own{i}"), "own", "zebra zebra zebra");
    }
    comment("theirs", "other", "one zebra among a good many other words here");
    c.execute(
        "INSERT INTO documents(id, title, body, revision, created_ms, updated_ms) VALUES('d1', 'zebra doc', '', 1, 0, 0)",
        [],
    )
    .unwrap();
    index_results(&c, "own", &["zebra.md".into()]).unwrap();

    let h = query(&c, "zebra", Some("own"), |_| true).unwrap();
    assert_eq!(ids(&h.comments), ["theirs"]);
    assert!(h.tasks.is_empty() && h.results.is_empty());
    assert_eq!(ids(&h.documents), ["d1"], "documents have no task and stay");
}
```

- [ ] **Step 2: Run it** — `cargo test --workspace -- a_skipped_task_takes_no_slot`. Expected: compile error, `query` takes 3 arguments.

- [ ] **Step 3: Implement** the signature above. Add to the SQL `WHERE`:
  `AND (?6 IS NULL OR search.task_id IS NOT ?6)`. Without the `?6 IS NULL` part, a `None` skip
  would drop every document. Update the doc comment of `query`. Pass `None` in the `api.rs`
  handler, the `scheduler.rs` test, and the existing tests (`all` and the direct call).

- [ ] **Step 4: Run** `cargo test --workspace`. Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add docs/superpowers/specs/2026-12-02-agent-task-search-design.md docs/superpowers/plans/2026-12-02-agent-task-search.md
git commit -m "docs(search): design and plan for agent search"
git add crates/hyperhq/src/worker/search.rs crates/hyperhq/src/worker/api.rs crates/hyperhq/src/worker/scheduler.rs
git commit -m "feat(search): let a search skip one task"
```

### Task 2: MCP tool `search`

**Files:**
- Modify: `crates/hyperhq/src/worker/mcp.rs` (`tools`, `dispatch`, `CHAT_TOOLS`, tests)
- Modify: `crates/hyperhq/tests/e2e.rs` (tool name list of the smoke test)
- Modify: `docs/architecture.md` (tool list and chat tool list)

**Interfaces:**
- Consumes: `search::query` from Task 1; `authz::visible`; `api::documents_on(c, project: Option<&str>)`
- Produces: MCP tool `search`, input `{"query": string}`, output `search::Hits` as JSON

- [ ] **Step 1: Write the failing tests** in `mcp.rs`

```rust
#[tokio::test]
async fn search_finds_earlier_work_but_not_the_runs_own_task() {
    let fx = fx().await;
    let (own, other) = (fx.task.clone(), fx.other_task.clone());
    fx.st.sched.db().call(move |c| {
        store::insert_comment(c, &own, "human", None, "quokka in my own thread")?;
        store::insert_comment(c, &other, "human", None, "the quokka export failed")?;
        Ok(())
    }).await.unwrap();
    let (_, v) = call(&fx, &fx.token, "search", json!({"query": "quok"})).await;
    assert_eq!(v["isError"], false, "{v}");
    let hits: Value = serde_json::from_str(&text(&v)).unwrap();
    assert_eq!(hits["comments"].as_array().unwrap().len(), 1, "{hits}");
    assert_eq!(hits["comments"][0]["task_id"], fx.other_task.as_str());
    let snippet = hits["comments"][0]["snippet"].as_str().unwrap();
    assert!(snippet.contains("quokka") && !snippet.contains(['\u{2}', '\u{3}']), "{snippet:?}");

    let (_, v) = call(&fx, &fx.token, "search", json!({"query": "!!!"})).await;
    assert_eq!(v["isError"], false, "{v}");
    let (_, v) = call(&fx, &fx.token, "search", json!({"query": "  "})).await;
    assert_eq!(v["isError"], true);
    assert!(text(&v).contains("`query` is required"), "{v}");
}

#[tokio::test]
async fn search_leaves_out_documents_that_are_switched_off() {
    let fx = fx().await;
    let (_, ops) = human(&fx, "POST", "/projects", json!({"name": "ops"})).await;
    let (_, app) = human(&fx, "POST", "/projects", json!({"name": "app"})).await;
    human(&fx, "POST", "/documents", json!({"title": "Company quokka"})).await;
    human(&fx, "POST", "/documents", json!({"title": "Ops quokka", "project_id": ops["id"]})).await;
    let titles = async || {
        let (_, v) = call(&fx, &fx.token, "search", json!({"query": "quokka"})).await;
        let hits: Value = serde_json::from_str(&text(&v)).unwrap();
        let mut t: Vec<String> = hits["documents"].as_array().unwrap().iter()
            .map(|h| h["title"].as_str().unwrap().to_owned()).collect();
        t.sort();
        t
    };
    assert_eq!(titles().await, ["Company quokka", "Ops quokka"]);
    human(&fx, "PUT", "/settings/documents", json!({"value": "off", "project_id": ops["id"]})).await;
    assert_eq!(titles().await, ["Company quokka"]);
    // Off in the run's own project: no pages at all.
    let (task, project) = (fx.task.clone(), app["id"].as_str().unwrap().to_owned());
    fx.st.sched.db().call(move |c| {
        Ok(c.execute("UPDATE tasks SET project_id=?2 WHERE id=?1", params![task, project])?)
    }).await.unwrap();
    human(&fx, "PUT", "/settings/documents", json!({"value": "off", "project_id": app["id"]})).await;
    assert!(titles().await.is_empty());
}
```

Test 3: extend `a_chat_reads_but_does_not_change_work`. The expected names become
`["get_task", "get_comments", "search", "approve", "read_knowledge"]`, and add:

```rust
let (_, v) = call(&fx, &token, "search", json!({"query": "main"})).await;
assert_eq!(v["isError"], false, "{v}");
assert!(text(&v).contains(&fx.task), "a chat has no own task to skip: {v}");
```

- [ ] **Step 2: Run** `cargo test --workspace -- search_ a_chat_reads`. Expected: the new and changed tests FAIL (no tool `search`).

- [ ] **Step 3: Implement** in `mcp.rs`
  - Schema in `tools()` directly after `get_comments`; `query` is required. Description:
    "Search earlier work: tasks, comments, documents and result file names. Every word must appear
    (as the start of a word), so use two or three words. Read a hit with get_task, get_comments or
    read_knowledge. Result files of other tasks are named but cannot be opened."
  - Add `"search"` to `CHAT_TOOLS`.
  - Arm `"search"` in `dispatch`: `required(&args, "query")`; the run's project is `None` for a chat,
    else `task_or_404(c, &caller.task_id)?.project_id`; skip is `None` for a chat, else the run's
    task (`caller.task_id`, not the `task_id` argument). `see` is `visible(&actor, o)` and, for
    `Object::Document { project }`, also `documents_on` for the run's project and for `project`
    (an error counts as hidden).
  - Remove both `search::MARK` strings from every snippet of all four lists.

- [ ] **Step 4:** Add `"search"` to the tool list in `tests/e2e.rs` and to both lists in
  `docs/architecture.md` (the paragraph starting "Tools (`src/worker/mcp.rs`"), and to the read tools named in row C of the
  security table.

- [ ] **Step 5: Verify**
  - `cargo test --workspace` — PASS
  - `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` — clean
  - `pnpm test` in `web/` — PASS (ask before `pnpm install`)
  - `cargo test -p hyperhq --test e2e -- --ignored smoke` — PASS; runs the real CLI on the user's
    subscription, once.

- [ ] **Step 6: Commit**

```bash
git add crates/hyperhq/src/worker/mcp.rs crates/hyperhq/tests/e2e.rs docs/architecture.md
git commit -m "feat(mcp): let agents search earlier work"
```
