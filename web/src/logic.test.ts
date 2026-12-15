import { describe as suite, expect, it, vi } from "vitest";
import { ADMIN_SECTIONS, href, parse, type Route } from "./router";
import { clampCursor, dueState, groupByStatus, loadBoardPrefs, matches, moveCursor, saveBoardPrefs, sortList } from "./board";
import { splitLabels } from "./views/Board";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { Markdown } from "./markdown";
import { describe } from "./events";
import { annotate, newVersion, type Agent, type DocComment, type Project, type Task } from "./api";
import { findKey, keyList, keyText } from "./hotkeys";
import { draftTitle, landsIn } from "./views/NewTask";
import { Pane } from "./views/common";
import { forMe, fyi, toEntries } from "./views/Inbox";
import { jumpGroups, jumpHits, liveText, navBlocks, ReloadHint, shellState, snippetParts, type JumpItem } from "./App";

suite("router", () => {
  it("round-trips every route", () => {
    const routes: Route[] = [
      ...(["me", "dashboard", "inbox", "board", "docs", "notes", "projects", "departments", "agents", "people", "mission", "costs"] as const).map((view) => ({ view })),
      ...(["task", "department", "agent", "chat", "doc", "note"] as const).map((view) => ({ view, id: "x/1" })),
      ...ADMIN_SECTIONS.map(([section]) => ({ view: "admin" as const, section })),
      { view: "task", id: "x/1", run: "r/1" },
    ];
    for (const r of routes) expect(parse(href(r))).toEqual(r);
  });
  it("maps urls and falls back", () => {
    expect(parse("#/tasks/t%2F1")).toEqual({ view: "task", id: "t/1" });
    expect(parse("#/tasks/t1/runs/r1")).toEqual({ view: "task", id: "t1", run: "r1" });
    expect(parse("#/")).toEqual({ view: "inbox" });
    expect(parse("#/c/lab")).toEqual({ view: "inbox" });
    expect(parse("#/admin/nope")).toEqual({ view: "admin", section: "settings" });
    expect(href({ view: "agents" })).toBe("#/team/agents");
    expect(href({ view: "department", id: "d1" })).toBe("#/team/departments/d1");
    // Routines live on the department page now.
    expect(parse("#/admin/routines")).toEqual({ view: "admin", section: "settings" });
    // Agent templates live on the Agents page now.
    expect(parse("#/admin/templates")).toEqual({ view: "agents" });
    expect(href({ view: "chat", id: "c1" })).toBe("#/team/chats/c1");
  });
});

const task = (id: string, status: string, priority = "normal", updated_ms = 0): Task => ({
  id, title: id, description: "", status, assignee_agent_id: null, assignee_user_id: null, held: false, project_id: null, goal_id: null,
  parent_task_id: null, labels: [], priority, due_ms: null, created_ms: 0, updated_ms, department_id: "general", triage: false,
});

suite("board", () => {
  it("groups tasks by status in the fixed order", () => {
    const cols = groupByStatus(
      [task("a", "open", "low", 5), task("b", "open", "urgent", 1), task("c", "cancelled"), task("d", "blocked")],
      false,
    );
    expect(Object.keys(cols)).toEqual(["open", "in_progress", "in_review", "blocked", "done"]);
    expect(cols.open.map((t) => t.id)).toEqual(["b", "a"]);
    expect(groupByStatus([task("c", "cancelled")], true).cancelled).toHaveLength(1);
  });

  it("filters by title, @assignee and #label; every word must match", () => {
    const t = { ...task("Fix login redirect", "open"), labels: ["auth", "web"] };
    expect(matches(t, "coder", "")).toBe(true);
    expect(matches(t, "coder", "LOGIN")).toBe(true);
    expect(matches(t, "coder", "@cod #auth")).toBe(true);
    expect(matches(t, "coder", "#cod")).toBe(false);
    expect(matches(t, "coder", "login @scout")).toBe(false);
    expect(matches(t, "coder", "web")).toBe(true);
  });

  it("keeps the cursor on a card and skips empty columns", () => {
    const sizes = [2, 0, 3, 0, 1];
    expect(clampCursor(sizes, { c: 1, r: 4 })).toEqual({ c: 0, r: 0 });
    expect(clampCursor(sizes, { c: 2, r: 9 })).toEqual({ c: 2, r: 2 });
    expect(clampCursor([0, 0], { c: 1, r: 1 })).toEqual({ c: 0, r: 0 });
    expect(moveCursor(sizes, { c: 0, r: 1 }, 1, 0)).toEqual({ c: 2, r: 1 });
    expect(moveCursor(sizes, { c: 2, r: 2 }, 1, 0)).toEqual({ c: 4, r: 0 });
    expect(moveCursor(sizes, { c: 4, r: 0 }, 1, 0)).toEqual({ c: 4, r: 0 });
    expect(moveCursor(sizes, { c: 0, r: 0 }, -1, 0)).toEqual({ c: 0, r: 0 });
    expect(moveCursor(sizes, { c: 2, r: 2 }, 0, 1)).toEqual({ c: 2, r: 2 });
    expect(moveCursor(sizes, { c: 2, r: 0 }, 0, -1)).toEqual({ c: 2, r: 0 });
    expect(moveCursor([0, 0], { c: 0, r: 0 }, 1, 1)).toEqual({ c: 0, r: 0 });
  });

  it("marks due dates that have come, except on finished tasks", () => {
    const now = new Date(2026, 10, 8, 12).getTime();
    const due = (d: Date, status = "open") => dueState({ ...task("t", status), due_ms: d.getTime() }, now);
    expect(due(new Date(2026, 10, 7, 23))).toBe("overdue");
    expect(due(new Date(2026, 10, 8, 23, 59))).toBe("today");
    expect(due(new Date(2026, 10, 9, 0, 1))).toBe(null);
    expect(due(new Date(2026, 10, 7), "done")).toBe(null);
    expect(dueState(task("t", "open"), now)).toBe(null);
  });

  it("lists by newest activity by default; other orders fall back to it", () => {
    const ts = [
      { ...task("a", "done", "urgent", 10), activity_ms: 50 },
      { ...task("b", "open", "low", 40) },
      { ...task("c", "open", "urgent", 30), activity_ms: 30, due_ms: 5 },
      { ...task("d", "blocked", "normal", 20), created_ms: 9 },
    ];
    const ids = (by: string) => sortList(ts, by).map((t) => t.id);
    expect(ids("updated")).toEqual(["a", "b", "c", "d"]);
    expect(ids("nonsense")).toEqual(["a", "b", "c", "d"]);
    expect(ids("priority")).toEqual(["a", "c", "d", "b"]);
    expect(ids("status")).toEqual(["b", "c", "d", "a"]);
    expect(ids("due")).toEqual(["c", "a", "b", "d"]);
    expect(ids("created")).toEqual(["d", "a", "b", "c"]);
  });

  it("keeps the view and order a person picked, and survives storage that fails", () => {
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => store.set(k, v) });
    expect(loadBoardPrefs()).toEqual({ view: "board", sort: "updated" });
    saveBoardPrefs({ view: "list", sort: "priority" });
    expect(loadBoardPrefs()).toEqual({ view: "list", sort: "priority" });
    store.set("board-prefs", JSON.stringify({ view: "grid", sort: "x" }));
    expect(loadBoardPrefs()).toEqual({ view: "board", sort: "updated" });
    vi.stubGlobal("localStorage", { getItem: () => { throw new Error("blocked"); }, setItem: () => { throw new Error("blocked"); } });
    expect(loadBoardPrefs()).toEqual({ view: "board", sort: "updated" });
    expect(() => saveBoardPrefs({ view: "list", sort: "updated" })).not.toThrow();
    vi.unstubAllGlobals();
  });
});

suite("events", () => {
  it("renders stream events as readable lines", () => {
    const tool = JSON.stringify({
      type: "assistant",
      message: { content: [{ type: "text", text: "Checking." }, { type: "tool_use", name: "Bash", input: { command: "df -h" } }] },
    });
    expect(describe(tool)).toEqual([
      { kind: "text", text: "Checking." },
      { kind: "tool", text: "Bash: df -h" },
    ]);
    expect(describe(JSON.stringify({ type: "result", subtype: "success", is_error: false, result: "Done." }))).toEqual([
      { kind: "result", text: "Done." },
    ]);
    expect(describe(JSON.stringify({ type: "result", subtype: "success", is_error: true, result: "Not logged in" }))[0].kind).toBe("error");
    expect(describe("garbage")).toEqual([]);
    const result = JSON.stringify({ type: "user", message: { content: [{ type: "tool_result", content: "x".repeat(400) }] } });
    expect(describe(result)[0].text).toHaveLength(2 + 300 + 1);
  });
});

suite("documents", () => {
  const c = (id: string, quote: string, created_ms: number, resolved_ms: number | null = null): DocComment => ({
    id, revision: 1, quote, body: "", author_kind: "human", author_id: null, created_ms, resolved_ms,
  });
  it("puts open comments first and flags changed passages", () => {
    const out = annotate([c("a", "old words", 1, 5), c("b", "kept", 2), c("c", "gone", 3)], "text that kept going");
    expect(out.map((x) => [x.id, x.outdated])).toEqual([["b", false], ["c", true], ["a", true]]);
  });
});

suite("labels", () => {
  it("splits a comma-separated field", () => {
    expect(splitLabels(" ops, infra,,  ")).toEqual(["ops", "infra"]);
    expect(splitLabels("")).toEqual([]);
  });
});

suite("markdown", () => {
  const html = (text: string) => renderToStaticMarkup(createElement(Markdown, { text }));
  it("renders the common blocks", () => {
    expect(html("# Report\n\nAll **good**, see `df -h`.\n\n- one\n- two\n\n```\nraw <b>\n```")).toBe(
      '<div class="markdown"><h3>Report</h3><p>All <strong>good</strong>, see <code>df -h</code>.</p>'
        + "<ul><li>one</li><li>two</li></ul><pre><code>raw &lt;b&gt;</code></pre></div>",
    );
  });
  it("renders tables with alignment and escaped pipes", () => {
    expect(html("| Run | Result |\n|---|--:|\n| 1 | `a\\|b` |\n| 2 |\n\nafter")).toBe(
      '<div class="markdown"><div class="md-table"><table><thead><tr><th>Run</th><th style="text-align:right">Result</th></tr></thead>'
        + '<tbody><tr><td>1</td><td style="text-align:right"><code>a|b</code></td></tr><tr><td>2</td><td style="text-align:right"></td></tr></tbody></table></div>'
        + "<p>after</p></div>",
    );
    // A pipe in prose is no table without a separator row.
    expect(html("a | b\nc")).toBe('<div class="markdown"><p>a | b c</p></div>');
  });
  it("nests indented list items", () => {
    expect(html("- a\n  - b\n  - c\n- d\n1. e")).toBe(
      '<div class="markdown"><ul><li>a<ul><li>b</li><li>c</li></ul></li><li>d</li></ul><ol><li>e</li></ol></div>',
    );
  });
  it("keeps the numbering of lists with blank lines between items", () => {
    expect(html("1. **a** x\n\n2. b\n   - c\n\n3. d\n   more\n\nafter")).toBe(
      '<div class="markdown"><ol><li><strong>a</strong> x</li><li>b<ul><li>c</li></ul></li><li>d more</li></ol><p>after</p></div>',
    );
    // A list interrupted by a paragraph continues from its own number.
    expect(html("1. a\n\ntext\n\n2. b")).toBe('<div class="markdown"><ol><li>a</li></ol><p>text</p><ol start="2"><li>b</li></ol></div>');
    const breaks = renderToStaticMarkup(createElement(Markdown, { text: "1. a\n\n2. b", breaks: true }));
    expect(breaks).toBe('<div class="markdown"><ol><li>a</li><li>b</li></ol></div>');
  });
  it("keeps single line breaks only when asked", () => {
    const breaks = renderToStaticMarkup(createElement(Markdown, { text: "one\ntwo", breaks: true }));
    expect(breaks).toBe('<div class="markdown"><p>one<br/>two</p></div>');
    expect(html("one\ntwo")).toBe('<div class="markdown"><p>one two</p></div>');
  });
  it("stays fast on hostile input", () => {
    for (const evil of ["# a" + " ".repeat(20000) + "x", "_a ".repeat(40000), "[a".repeat(60000), "*a ".repeat(40000), "`a".repeat(60000), "|-\n".repeat(40000), "- a\n".repeat(20000), "1. a\n\n".repeat(20000), "- a\n  b\n".repeat(20000)]) {
      const t = performance.now();
      html(evil);
      expect(performance.now() - t, evil.slice(0, 8)).toBeLessThan(1000);
    }
  });
  it("never lets markup or script links through", () => {
    expect(html("<script>alert(1)</script> [x](javascript:alert(1)) [ok](https://example.org)")).toBe(
      '<div class="markdown"><p>&lt;script&gt;alert(1)&lt;/script&gt; [x](javascript:alert(1)) '
        + '<a href="https://example.org" target="_blank" rel="noopener noreferrer">ok</a></p></div>',
    );
  });
});

suite("hotkeys", () => {
  const run = () => undefined;
  it("expands labels into keys", () => {
    expect(keyList("1-3")).toEqual(["1", "2", "3"]);
    expect(keyList("j/k")).toEqual(["j", "k"]);
    expect(keyList("[/]")).toEqual(["[", "]"]);
    expect(keyList("esc")).toEqual(["Escape"]);
    expect(keyList("/")).toEqual(["/"]);
  });
  it("shows key names as symbols", () => {
    expect(keyText("enter")).toBe("↵");
    expect(keyText("shift+enter")).toBe("⇧↵");
    expect(keyText("ctrl+enter")).toBe("⌃↵");
    expect(keyText("esc")).toBe("⎋");
    expect(keyText("[/]")).toBe("[ ]");
    expect(keyText("j/k")).toBe("j/k");
  });
  it("lets page keys win and binds pane keys to their pane", () => {
    const page = [{ key: "a", text: "allow", run, pane: "detail" }, { key: "n", text: "new", run }];
    const global = [{ key: "n", text: "global new", run }, { key: "a", text: "global a", run }];
    expect(findKey([page, global], "n", undefined)?.text).toBe("new");
    expect(findKey([page, global], "a", "detail")?.text).toBe("allow");
    expect(findKey([page, global], "a", "list")?.text).toBe("global a");
    expect(findKey([page, global], "x", undefined)).toBeUndefined();
  });
});

suite("new task", () => {
  it("takes a provisional title from the first line", () => {
    expect(draftTitle("  Fix the login\nmore text")).toBe("Fix the login");
    const long = "After a fresh login the app always opens the inbox instead of the page you came from";
    const t = draftTitle(long);
    expect(t.endsWith("…")).toBe(true);
    expect(t.length).toBeLessThanOrEqual(61);
    expect(long.startsWith(t.slice(0, -1))).toBe(true);
  });
  it("names the department a task lands in: picked, project's, agent assignee's, mine", () => {
    const project = { department_id: "dev" } as Project;
    const nova = { department_id: "ops" } as Agent;
    expect(landsIn("hr", project, nova, ["general"])).toBe("hr");
    expect(landsIn("", project, nova, ["general"])).toBe("dev");
    expect(landsIn("", undefined, nova, ["general"])).toBe("ops");
    expect(landsIn("", undefined, undefined, ["general", "ops"])).toBe("general");
    expect(landsIn("", undefined, undefined, [])).toBeUndefined();
  });
});

suite("pane", () => {
  it("is a fieldset with its title as legend heading, a form with onSubmit", () => {
    expect(renderToStaticMarkup(createElement(Pane, { title: "inbox", h1: true, name: "list", children: "x" })))
      .toBe('<fieldset class="pane" data-pane="list" tabindex="-1"><legend><h1>inbox</h1></legend>x</fieldset>');
    expect(renderToStaticMarkup(createElement(Pane, { title: "new", onSubmit: () => undefined, children: "x" })))
      .toBe('<form class="pane-form"><fieldset class="pane" tabindex="-1"><legend><h2>new</h2></legend>x</fieldset></form>');
  });
});

suite("inbox entries", () => {
  const calls: unknown[][] = [];
  const call = (async (...a: unknown[]) => { calls.push(a); }) as never;
  const none = { items: [], approvals: [], plans: [], mails: [], gates: [], proposals: [], names: new Map([["a1", "nova"]]) };
  it("turns each source into an entry with its verbs", async () => {
    const [a] = toEntries({ ...none, approvals: [{ id: "a1", task_id: "t", agent: "coder", tool_name: "Bash", input: { command: "ls" }, status: "pending", created_ms: 1 }] }, call);
    expect(a).toMatchObject({ id: "approval:a1", from: "coder", code: "$ ls", yes: "Allow", no: "Deny", reason: true });
    await a.decide!(false, "no");
    expect(calls.pop()).toEqual(["POST", "/approvals/a1/decide", { allow: false, reason: "no" }]);
  });
  it("a sudo request shows who runs what, where and why", () => {
    const ask = (sudo: unknown) => ({ id: "a1", task_id: "t", agent: "ios", tool_name: "request_sudo", input: { command: "id", reason: "r", run_as: "root" }, status: "pending", created_ms: 1, sudo }) as never;
    const sudo = { runner: "mac", run_as: "root", reason: "to test the package", decidable: true };
    const [mine, theirs, plain] = toEntries({ ...none, approvals: [ask(sudo), ask({ ...sudo, run_as: "admin", decidable: false }), ask(null)] }, call);
    expect(mine).toMatchObject({ title: "ios wants to run a command as root on mac", body: "to test the package", code: "$ id", yes: "Allow", no: "Deny", note: "Files this command uses can change until it runs.", personal: true });
    expect(theirs).toMatchObject({ title: "ios wants to run a command as admin on mac", code: "$ id", note: "Only a company admin can decide this." });
    expect([theirs.yes, theirs.no, theirs.decide, theirs.personal]).toEqual([undefined, undefined, undefined, undefined]);
    // An admin of another department still sees the one they can decide.
    const tasks = new Map([["t", { department_id: "b" }]]) as never;
    expect(forMe([mine, theirs, plain], tasks, ["a"], false)).toEqual([mine]);
    // The tool's name alone proves nothing: an agent can ask for any name.
    expect(plain).toMatchObject({ title: "ios wants to use request_sudo", yes: "Allow" });
    expect([plain.body, plain.note]).toEqual([undefined, undefined]);
  });
  it("sorts gates, questions and notices by what they let you do", () => {
    const gate = (decidable: boolean) => ({ id: "g", gate: "deploy", task_id: "t", action: "x", detail: "", state: "pending", decidable, created_ms: 1 });
    const item = (kind: string) => ({ id: kind, kind, user_id: null, agent_id: kind === "question" ? "a1" : null, task_id: "t", message: "m", count: 1, updated_ms: 1, choices: null });
    const [open, closed] = toEntries({ ...none, gates: [gate(true), gate(false)] }, call);
    expect([open.yes, closed.yes, closed.note]).toEqual(["Approve", undefined, "Decided at the gate itself."]);
    const [q, review, notice, auth] = toEntries({ ...none, items: [item("question"), item("delivery_review"), item("run_failed"), item("auth_failure")] }, call);
    expect([fyi(q), fyi(review), fyi(notice), fyi(auth)]).toEqual([false, false, true, false]);
    expect([q.decide, review.yes, notice.no]).toEqual([undefined, "Let through", "Dismiss"]);
    expect([q.from, notice.from]).toEqual(["nova", null]);
  });
  it("answers a question with one of its options, as a comment", async () => {
    const item = { id: "q", kind: "question", user_id: null, agent_id: null, task_id: "t", message: "m", count: 1, updated_ms: 1 };
    const choices = { recommended: 1, options: [{ label: "sdb", consequence: "Wipes it." }, { label: "sdc", consequence: null }] };
    const [card, plain] = toEntries({ ...none, items: [{ ...item, choices }, { ...item, choices: null }] }, call);
    expect([card.choices, card.decide, plain.choices, plain.answer]).toEqual([choices, undefined, undefined, undefined]);
    await card.answer!("sdc");
    expect(calls.pop()).toEqual(["POST", "/tasks/t/comments", { body: "Answer: sdc" }]);
  });
  it("tells a proposed new agent from a change", () => {
    const prop = (target: string | null, new_agent: string | null) => ({ id: "p", from: "lead", target, new_agent, agent_md: "", reason: "r", status: "pending" });
    const [change, fresh] = toEntries({ ...none, proposals: [prop("scout", null), prop(null, "scribe")] }, call);
    expect([change.label, change.yes, change.title]).toEqual(["Agent change", "Apply", "lead proposes a change to scout"]);
    expect([fresh.label, fresh.yes, fresh.title]).toEqual(["New agent", "Create", "lead proposes a new agent scribe"]);
  });
  it("warns which secrets applying a proposal grants and confirms exactly those", async () => {
    const prop = { id: "p", from: "lead", target: "scout", agent_md: "", reason: "r", status: "pending" };
    const [plain, grants] = toEntries({ ...none, proposals: [{ ...prop, grants: [] }, { ...prop, grants: ["A", "B"] }] }, call);
    expect([plain.warn, grants.warn]).toEqual([undefined, "Apply also grants this agent the secrets: A, B"]);
    await grants.decide!(true, "");
    expect(calls.pop()).toEqual(["POST", "/proposals/p/decide", { apply: true, grants: ["A", "B"] }]);
  });
});

suite("nav", () => {
  const texts = (role: string, owner: boolean) => navBlocks(role, owner).map((b) => [b.title, b.items.map((i) => i.text)]);
  it("gives members work, team and company", () => {
    expect(texts("member", false)).toEqual([
      ["work", ["Dashboard", "Inbox", "Board", "Projects", "Docs", "Notes"]],
      ["team", ["Departments", "Agents", "People"]],
      ["company", ["Mission & goals", "Costs"]],
    ]);
  });
  it("adds the admin block; System opens Instance for the Owner, the audit log for other admins", () => {
    expect(texts("admin", false).at(-1)).toEqual(["admin", ["Settings", "Claude access", "Integrations", "System"]]);
    const system = (owner: boolean) => navBlocks("admin", owner).at(-1)!.items.at(-1)!.route;
    expect(system(true)).toEqual({ view: "admin", section: "system" });
    expect(system(false)).toEqual({ view: "admin", section: "audit" });
    expect(texts("member", true)).toHaveLength(3);
  });
  it("gives the Dashboard d and numbers the other items 1-9 in order", () => {
    const items = navBlocks("admin", true).flatMap((b) => b.items).slice(1);
    expect(navBlocks("member", false)[0].items[0].key).toBe("d");
    expect(items.slice(0, 9).map((i) => [i.key, i.text])).toEqual([
      ["1", "Inbox"], ["2", "Board"], ["3", "Projects"], ["4", "Docs"], ["5", "Notes"], ["6", "Departments"],
      ["7", "Agents"], ["8", "People"], ["9", "Mission & goals"],
    ]);
    expect(items.slice(9).every((i) => i.key === " ")).toBe(true);
  });
});

suite("shellState", () => {
  it("maps the /me status to a shell state", () => {
    expect(shellState(200)).toBe("ready");
    expect(shellState(403)).toBe("not-member");
    expect(shellState(503)).toBe("no-company");
    expect(shellState(502)).toBe("unreachable");
  });
});

suite("status line", () => {
  it("counts running runs before the month", () => {
    const usage = { agents: [], total: [{ key: null, tokens: 2_500_000, runs: 9 }], budgets: [] };
    expect(liveText(5, 2, usage)).toBe("● 2 running · 5 agents · 2.5M tokens this month");
    expect(liveText(5, 0, null)).toBe("○ idle · 5 agents · 0.0M tokens this month");
  });
  it("offers a reload once the server answers with another version than the first", () => {
    expect(newVersion(null)).toBe(false);
    expect(newVersion("0.2.0")).toBe(false);
    expect(newVersion(null)).toBe(false);
    expect(newVersion("0.2.0")).toBe(false);
    expect(newVersion("0.3.0")).toBe(true);
    expect(newVersion("0.3.0")).toBe(false);
    expect(renderToStaticMarkup(createElement(ReloadHint))).toContain("new version available");
  });
});

suite("search", () => {
  const items: JumpItem[] = [
    { text: "Board", hint: "section", route: { view: "board" } },
    { text: "nova", hint: "agent", route: { view: "agent", id: "a1" } },
    { text: "Set up nightly backups", hint: "task", route: { view: "task", id: "t1" } },
  ];
  it("needs every word, ignores case and keeps the order of sections, agents, tasks", () => {
    expect(jumpHits(items, " ")).toEqual([]);
    expect(jumpHits(items, "BACK night").map((i) => i.text)).toEqual(["Set up nightly backups"]);
    expect(jumpHits(items, "o").map((i) => i.hint)).toEqual(["section", "agent"]);
    expect(jumpHits(Array(12).fill(items[0]), "board")).toHaveLength(8);
  });
  it("groups the server's hits by kind after the title hits, without repeating a task", () => {
    const hit = (id: string, title: string, extra: object = {}) => ({ id, task_id: null, title, status: null, snippet: "", ...extra });
    const groups = jumpGroups(jumpHits(items, "backups"), {
      tasks: [hit("t1", "Set up nightly backups", { task_id: "t1", status: "open" }), hit("t2", "Restore drill", { task_id: "t2", status: "in_review", snippet: "test the \u0002backups\u0003" })],
      comments: [hit("c1", "Restore drill", { task_id: "t2", status: "in_review", snippet: "\u0002backups\u0003 failed" }), hit("c2", "Restore drill", { task_id: "t2" })],
      documents: [hit("d1", "Runbook", { snippet: "nightly \u0002backups\u0003" })],
      results: [hit("backups.log", "Restore drill", { task_id: "t2" })],
    });
    expect(groups.map((g) => [g.label, g.items.map((i) => [i.text, i.hint, href(i.route)])])).toEqual([
      ["", [["Set up nightly backups", "task", "#/tasks/t1"]]],
      ["tasks", [["Restore drill", "task · in review", "#/tasks/t2"]]],
      ["comments", [["Restore drill", "comment on a task · in review", "#/tasks/t2"], ["Restore drill", "comment on a task", "#/tasks/t2"]]],
      ["documents", [["Runbook", "document", "#/docs/d1"]]],
      ["result files", [["backups.log", "result of Restore drill", "#/tasks/t2"]]],
    ]);
    // Rows of one list need distinct keys, also two comments on one task.
    const keys = groups.flatMap((g) => g.items.map((i) => i.key ?? href(i.route)));
    expect(new Set(keys).size).toBe(keys.length);
    // Before the server answers, and when it finds nothing, only the title hits show.
    expect(jumpGroups([], undefined)).toEqual([]);
    expect(jumpGroups(jumpHits(items, "nova"), { tasks: [], comments: [], documents: [], results: [] }).map((g) => g.label)).toEqual([""]);
  });
  it("splits a snippet at its match marks", () => {
    expect(snippetParts("test the \u0002backups\u0003 and \u0002back\u0003")).toEqual(["test the ", "backups", " and ", "back", ""]);
    expect(snippetParts("no match")).toEqual(["no match"]);
  });
});
