import { describe as suite, expect, it } from "vitest";
import { bar, decisionText, lanes, loadSpan, place, span, type TlDecision, type TlRun } from "./Timeline";

const at = (d: number, h: number, m = 0) => new Date(2026, 10, d, h, m).getTime();
const now = at(17, 10, 15);
const run = (id: string, extra: Partial<TlRun> = {}): TlRun => ({
  agent_id: "a1", kind: "task", status: "finished", outcome: "success", started_ms: at(17, 7), ended_ms: at(17, 8),
  wait_end_ms: null, run_id: id, task_id: "t1", chat_id: null, ...extra,
});
const decision = (user_id: string, extra: Partial<TlDecision> = {}): TlDecision => ({ user_id, ts_ms: at(17, 7, 40), kind: "plan", ok: true, task_id: "t1", ...extra });

suite("timeline", () => {
  it("loads each range from its first midnight until now", () => {
    expect(loadSpan("today", now).from).toBe(at(17, 0));
    expect(loadSpan("7d", now).from).toBe(at(11, 0));
    expect(loadSpan("30d", now).from).toBe(new Date(2026, 9, 19).getTime());
    expect(loadSpan("30d", now).to).toBeGreaterThan(now);
  });

  it("draws today from the first run's hour to two hours after now, hourly", () => {
    const s = span("today", now, at(17, 6, 30));
    expect([s.from, s.to]).toEqual([at(17, 6), at(17, 12)]);
    expect(s.ticks.map((t) => t.label)).toEqual(["06", "07", "08", "09", "10", "11", "12"]);
    // Nothing yet today: the last two hours; never before midnight.
    expect(span("today", now, null).from).toBe(at(17, 8));
    expect(span("today", at(17, 0, 30), null).from).toBe(at(17, 0));
    // A long day gets a tick every second hour.
    expect(span("today", at(17, 20), at(17, 1)).ticks.map((t) => t.label).slice(0, 3)).toEqual(["01", "03", "05"]);
  });

  it("draws 7 and 30 days up to the next midnight with day ticks", () => {
    const w = span("7d", now, null);
    expect([w.from, w.to]).toEqual([at(11, 0), at(18, 0)]);
    expect(w.ticks.map((t) => t.label)).toEqual(["Wed", "Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"]);
    expect(span("30d", now, null).ticks).toHaveLength(7);
  });

  it("places stretches in % of the window, clipped, with a minimum width", () => {
    const [from, to] = [at(17, 6), at(17, 12)];
    const hour = place(at(17, 7), at(17, 8), from, to)!;
    expect([hour.left, hour.width].map((x) => x.toFixed(3))).toEqual(["16.667", "16.667"]);
    // Started before the window: clipped to its start.
    const early = place(at(17, 5), at(17, 7), from, to)!;
    expect([early.left, early.width.toFixed(3)]).toEqual([0, "16.667"]);
    expect(place(at(17, 9), at(17, 9), from, to)?.width).toBe(0.4);
    expect(place(at(17, 11, 59), at(17, 11, 59), from, to)?.left).toBe(99.6);
    expect(place(at(17, 13), at(17, 14), from, to)).toBeNull();
    expect(place(at(17, 4), at(17, 5), from, to)).toBeNull();
  });

  it("colours runs by state; a run waiting for a person lasts until the answer or now", () => {
    expect(bar(run("d"), now)).toEqual({ state: "done", end: at(17, 8) });
    expect(bar(run("r", { status: "running", ended_ms: null, outcome: null }), now)).toEqual({ state: "run", end: now });
    expect(bar(run("f", { outcome: "timeout_silence" }), now).state).toBe("fail");
    expect(bar(run("s", { outcome: "stopped" }), now).state).toBe("stop");
    expect(bar(run("i", { outcome: "interrupted" }), now).state).toBe("stop");
    expect(bar(run("w", { outcome: "waiting_human" }), now)).toEqual({ state: "wait", end: now });
    expect(bar(run("w", { outcome: "waiting_human", wait_end_ms: at(17, 9) }), now)).toEqual({ state: "wait", end: at(17, 9) });
  });

  it("gives every agent and person a lane, agents first, decisions on their person's lane", () => {
    const runs = [run("1"), run("2", { agent_id: "gone" })];
    const l = lanes([{ id: "a1", name: "atlas" }, { id: "a2", name: "scout" }], [{ id: "u1", name: "simon" }, { id: "u2", name: "eve" }], runs, [decision("u1")]);
    expect(l.map((x) => [x.name, x.agent, x.runs.map((r) => r.run_id), x.marks.length])).toEqual([
      ["atlas", true, ["1"], 0],
      ["scout", true, [], 0],
      ["an agent", true, ["2"], 0],
      ["simon", false, [], 1],
      ["eve", false, [], 0],
    ]);
  });

  it("names decisions", () => {
    expect([decisionText(decision("u")), decisionText(decision("u", { kind: "approval", ok: false })), decisionText(decision("u", { kind: "answer", ok: null })),
      decisionText(decision("u", { kind: "gate", ok: false })), decisionText(decision("u", { kind: "review", ok: true })),
      decisionText(decision("u", { kind: "question", ok: null }))])
      .toEqual(["approved a plan", "denied a tool", "answered a question", "refused a gate request", "passed on a delivery", "was asked a question, still open,"]);
  });
});
