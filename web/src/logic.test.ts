import { describe as suite, expect, it } from "vitest";
import { href, parse } from "./router";
import { groupByStatus } from "./board";
import { describe } from "./events";
import type { Task } from "./api";

suite("router", () => {
  it("parses and builds routes", () => {
    expect(parse("#/")).toEqual({ view: "home" });
    expect(parse("#/c/home")).toEqual({ view: "inbox", slug: "home" });
    expect(parse("#/c/home/board")).toEqual({ view: "board", slug: "home" });
    expect(parse("#/c/home/tasks/t%2F1")).toEqual({ view: "task", slug: "home", id: "t/1" });
    expect(parse("#/c/home/costs")).toEqual({ view: "costs", slug: "home" });
    expect(parse(href({ view: "chat", slug: "home", id: "c1" }))).toEqual({ view: "chat", slug: "home", id: "c1" });
    for (const r of [parse("#/c/home/agents/a1"), parse("#/c/lab/company"), parse("#/c/x/tasks/1")]) {
      expect(parse(href(r))).toEqual(r);
    }
  });
});

const task = (id: string, status: string, priority = "normal", updated_ms = 0): Task => ({
  id, title: id, description: "", status, assignee_agent_id: null, assignee_user_id: null, held: false, project_id: null, goal_id: null,
  parent_task_id: null, labels: [], priority, due_ms: null, created_ms: 0, updated_ms,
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
