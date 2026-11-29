import { describe as suite, expect, it } from "vitest";
import type { LiveRun, Task } from "../api";
import { ago, overview, progress, queueReason, type Queued } from "./Dashboard";
import type { Entry } from "./Inbox";

const now = new Date(2026, 10, 17, 10, 15).getTime();
const min = 60_000;
const task = (id: string, status: string, department_id = "ops", updated_ms = now - 90 * min): Task => ({
  id, title: `T ${id}`, description: "", status, assignee_agent_id: null, assignee_user_id: null, held: false, project_id: null, goal_id: null,
  parent_task_id: null, labels: [], priority: "normal", due_ms: null, created_ms: 0, updated_ms, department_id, triage: false,
});
const entry = (id: string, kind: string, task: string | null, ms: number, extra: Partial<Entry> = {}): Entry => ({
  id, kind, label: kind.replace(/_/g, " "), from: "scout", ms, title: `${kind} ${id}`, task, ...extra,
});

suite("dashboard", () => {
  it("names the host a queued run waits for, after the agent's own run", () => {
    const q: Queued = { agent_id: "a", kind: "task", trigger: "assignment", created_ms: 0, not_before_ms: 0, run_id: "r", task_id: "t", waiting_for_hosts: ["xcode"] };
    const s = { paused: new Set<string>(), busy: new Set<string>(), now, name: () => "nova" };
    expect(queueReason(q, s)).toBe("waiting for host xcode");
    expect(queueReason(q, { ...s, busy: new Set(["a"]) })).toBe("waits for nova's current run");
    expect(queueReason({ ...q, waiting_for_hosts: undefined }, s)).toBe("starts soon");
    expect(queueReason({ ...q, waiting_for_hosts: undefined, waiting_for_runner: "mac" }, s)).toBe("waiting for runner mac");
  });

  it("says how long ago in short units", () => {
    expect([ago(now, now), ago(now - 45 * min, now), ago(now - 75 * min, now), ago(now - 120 * min, now), ago(now - 3 * 1440 * min, now)])
      .toEqual(["now", "45 min", "1 h 15", "2 h", "3 d"]);
    expect(ago(now + min, now)).toBe("now");
  });

  it("splits the inbox into waiting and failed, finds stuck tasks and today's done ones, and flags budgets from 80 %", () => {
    const tasks = new Map([
      task("q", "blocked"), task("f", "blocked"), task("dep", "blocked"), task("other", "blocked", "sales"),
      task("d1", "done", "ops", now - 10 * min), task("d0", "done", "ops", new Date(2026, 10, 16, 23).getTime()), task("open", "open"),
    ].map((t) => [t.id, t]));
    const entries = [
      entry("i1", "question", "q", now - 75 * min),
      entry("i2", "run_failed", "f", now - 85 * min, { no: "Dismiss", decide: async () => null }),
      entry("i3", "mail", "open", now - 105 * min, { yes: "Send", decide: async () => null }),
      entry("i4", "sync_conflict", null, now - 5 * min, { no: "Dismiss", decide: async () => null }),
      // Another department's card: not on this person's dashboard.
      entry("i5", "plan", "other", now, { yes: "Approve", decide: async () => null }),
    ];
    const budgets = [
      { scope: "company", id: "company", monthly_tokens: 10_000_000, used: 6_100_000 },
      { scope: "department", id: "ops", name: "ops", monthly_tokens: 10_000_000, used: 8_200_000 },
    ];
    const o = overview({ entries, tasks, own: ["ops"], budgets }, now);
    expect(o.waiting.map((e) => e.id)).toEqual(["i1", "i3"]);
    expect(o.failing.map((e) => e.id)).toEqual(["i2"]);
    expect(o.stuck.map((t) => t.id)).toEqual(["dep"]);
    expect(o.done.map((t) => t.id)).toEqual(["d1"]);
    expect(o.rows.map((r) => [r.chip, r.title, r.action?.text ?? null])).toEqual([
      ["question", "T q", "answer"],
      ["run failed", "T f", "open run"],
      ["blocked", "T dep", null],
      ["mail", "T open", "review"],
      ["budget 82 %", "department ops", null],
    ]);
    expect(o.rows.find((r) => r.chip === "run failed")?.tone).toBe("danger");
  });

  it("says what failed tasks hold up, each waiting task once", () => {
    const tasks = new Map([
      { ...task("f1", "blocked"), blocks: ["w1", "w2"] }, { ...task("f2", "blocked"), blocks: ["w2"] }, { ...task("ok", "open"), blocks: ["w3"] },
    ].map((t) => [t.id, t]));
    const entries = [entry("e1", "run_failed", "f1", now - min), entry("e2", "run_timeout", "f2", now - 2 * min), entry("e3", "question", "ok", now)];
    const o = overview({ entries, tasks, own: ["ops"], budgets: [] }, now);
    expect([...o.blocked].sort()).toEqual(["w1", "w2"]);
    expect(o.rows.map((r) => r.sub)).toEqual(["scout · question e3", "scout · run_failed e1 · blocks 2 more tasks", "scout · run_timeout e2 · blocks 1 more task"]);
  });

  it("shows a running run's tokens and last tool when the reader may see them", () => {
    const run = (tokens: number | null, tool: string | null): LiveRun => ({ agent_id: "a", kind: "task", started_ms: 0, run_id: "r", task_id: "t", tokens, tool });
    expect([progress(run(31_000, "Bash(df -h)")), progress(run(0, null)), progress(run(null, null))])
      .toEqual(["31.0k tokens · last: Bash(df -h)", "0 tokens", ""]);
  });

  it("counts every department for someone in none", () => {
    const tasks = new Map([task("x", "blocked", "sales")].map((t) => [t.id, t]));
    expect(overview({ entries: [], tasks, own: [], budgets: [] }, now).stuck).toHaveLength(1);
  });
});
