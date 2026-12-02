import { describe as suite, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { Agent, Department, Task } from "../api";
import { blocks, defaultDepartment, DepartmentField, inDepartment, orgOrder, OrgRows, shortModel, spend, tokens } from "./Agents";
import { SecretAccess, summaries, type Front } from "./AgentEditor";

suite("new agent department", () => {
  const dept = (id: string, created_ms: number) => ({ id, name: id, created_ms }) as Department;
  const two = [dept("ops", 2), dept("general", 1)];
  const field = (departments: Department[], value: string) =>
    renderToStaticMarkup(createElement(DepartmentField, { departments, value, onChange: () => undefined }));

  it("shows the select only with more than one department, on the creator's own or the oldest", () => {
    expect(field([two[1]], "general")).toBe("");
    expect(defaultDepartment(two, ["ops"])).toBe("ops");
    expect(defaultDepartment(two, ["gone"])).toBe("general");
    const html = field(two, defaultDepartment(two, ["ops"]));
    expect(html).toContain("<label>Department<select>");
    expect(html).toContain('<option value="ops" selected="">ops</option>');
  });

  it("sends the picked department", () => {
    expect(inDepartment({ name: "a" }, "ops")).toEqual({ name: "a", department_id: "ops" });
    expect(inDepartment({ name: "a" }, "").department_id).toBeUndefined();
  });
});

const agent = (name: string, reports_to: string | null = null, extra: Partial<Agent> = {}): Agent => ({
  id: `id-${name}`, name, model: "claude-sonnet-5-5", effort: "medium", title: null, role: null, reports_to,
  description: "", paused: false, owner_user_id: null, template: null, department_id: "general", avatar: null, ...extra,
});

suite("org chart", () => {
  it("orders agents as a tree with branches", () => {
    const order = orgOrder([agent("scout", "ceo"), agent("ceo"), agent("writer", "scout"), agent("coder", "ceo")]);
    expect(order.map((o) => `${o.branch}${o.agent.name}`)).toEqual(["ceo", "├─ scout", "│  └─ writer", "└─ coder"]);
  });

  it("lists agents in a cycle or under a missing manager once, as roots", () => {
    const order = orgOrder([agent("a", "b"), agent("b", "a"), agent("c", "gone")]);
    expect(order.map((o) => o.agent.name).sort()).toEqual(["a", "b", "c"]);
    expect(order.find((o) => o.agent.name === "c")?.branch).toBe("");
  });

  it("renders the rows: cursor, paused, task in progress, live status", () => {
    const tasks = [{ id: "t1", title: "Fix login", status: "in_progress", assignee_agent_id: "id-ceo", updated_ms: 1 } as Task];
    const report = { agents: [], budgets: [{ scope: "agent", id: "id-ceo", monthly_tokens: 1000, used: 850 }] };
    const live = [{ agent_id: "id-ceo", kind: "task" as const, started_ms: 1, run_id: "r1", task_id: "t1", tokens: null, tool: null }];
    const html = renderToStaticMarkup(createElement(OrgRows, {
      agents: [agent("ceo"), agent("coder", "ceo", { paused: true }), agent("qa")], tasks, report, live, cursor: "id-coder",
    }));
    expect(html).toContain('data-row="id-coder" aria-current="true"');
    expect(html).toContain("‖ paused");
    expect(html).toContain("Fix login");
    expect(html).toContain("85%");
    expect(html).toContain("working");
    expect(html).not.toContain('<a href="#/tasks/t1">working');
    expect(html).toContain("○ idle");
  });
});

suite("agent helpers", () => {
  it("shortens models, draws bars, formats tokens", () => {
    expect(shortModel("claude-opus-5-5")).toBe("opus");
    expect(shortModel("sonnet")).toBe("sonnet");
    expect(blocks(50, 10)).toBe("█████░░░░░");
    expect(blocks(140, 4)).toBe("████");
    expect(tokens(1_250_000)).toBe("1.3M");
    expect(tokens(12_400)).toBe("12k");
  });

  it("reads this month's spend; no budget means no percent", () => {
    const report = { agents: [{ key: "a", name: "a", tokens: 500, cost_usd: 1.5, runs: 3 }], budgets: [] };
    expect(spend("a", report)).toEqual({ tokens: 500, cost: 1.5, runs: 3, limit: null, pct: null });
    expect(spend("x", null).runs).toBe(0);
  });

  it("summarises the folded editor panes", () => {
    const f: Front = {
      name: "a", model: "sonnet", skills: ["x"], permissions: { may_push: true, may_merge: false },
      limits: { silence_timeout_min: 5, max_run_min: 0, chat_idle_min: 0 }, retry: { mode: "fixed", attempts: 2 }, ask_human: "assume",
    };
    expect(summaries(f)).toEqual({
      access: "1 skill · 0 connectors · 0 secrets",
      allowed: "auto mode · 1 of 7 allowed",
      limits: "no run limit · no budget",
      wrong: "retry 2 times · assumes and goes on",
    });
  });
});

suite("secret access", () => {
  const props = { listed: ["HELD", "LOOSE"], personal: false, busy: false, error: null, grant: () => undefined, drop: () => undefined };
  const html = (p: Partial<Parameters<typeof SecretAccess>[0]>) =>
    renderToStaticMarkup(createElement(SecretAccess, { ...props, access: [{ name: "HELD", direct: true, conditions: ["direct · tasks and chats"] }], free: null, ...p }));

  it("shows listed names no grant reaches, and controls to admins only", () => {
    expect(html({})).toContain("listed, not granted");
    expect(html({}).match(/listed, not granted/g)?.length).toBe(1);
    expect(html({})).not.toContain("Remove direct grant");
    expect(html({ free: ["NEW"] })).toContain('aria-label="Remove direct grant of HELD"');
    expect(html({ free: ["NEW"] })).toContain('<option value="NEW">');
    // Grants not loaded yet: nothing is called ungranted.
    expect(html({ access: null })).not.toContain("not granted");
  });
});
