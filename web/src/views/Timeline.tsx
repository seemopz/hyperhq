import { useState } from "react";
import { co } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { Avatar, ErrorLine, Pane } from "./common";
import { Segmented } from "./AgentEditor";

/// A started run (`/timeline`); run, task and chat are null when the reader may not see them (someone else's chat).
/// `wait_end_ms`: for a run that ended waiting for a person, when the wait ended (null: it still waits).
export interface TlRun {
  agent_id: string; kind: "task" | "chat"; status: string; outcome: string | null; started_ms: number; ended_ms: number | null;
  wait_end_ms: number | null; run_id: string | null; task_id: string | null; chat_id: string | null;
}
/// A person's decision: allowed or denied tool, approved or rejected plan, sent or discarded mail, agent change, answer;
/// or `question`: a question to them, still open.
export interface TlDecision { user_id: string; ts_ms: number; kind: "approval" | "plan" | "mail" | "proposal" | "answer" | "question" | "gate" | "review"; ok: boolean | null; task_id: string | null }
export type Range = "today" | "7d" | "30d";
export interface Lane { id: string; name: string; agent: boolean; runs: TlRun[]; marks: TlDecision[] }

const HOUR = 3_600_000;
const RANGES: [Range, string][] = [["today", "today"], ["7d", "7 d"], ["30d", "30 d"]];
const DAYS: Record<Range, number> = { today: 1, "7d": 7, "30d": 30 };
/// The narrowest bar in %: a five-minute run on 30 days would vanish (0.4 % is about 3 px at the 720 px minimum).
const MIN_WIDTH = 0.4;

/// Local midnight `back` days before `ms`'s day.
const midnight = (ms: number, back = 0) => {
  const d = new Date(ms);
  d.setHours(0, 0, 0, 0);
  d.setDate(d.getDate() - back);
  return d.getTime();
};
const floorHour = (ms: number) => {
  const d = new Date(ms);
  d.setMinutes(0, 0, 0);
  return d.getTime();
};

/// What to load for a range: from its first midnight until now.
export const loadSpan = (range: Range, now: number) => ({ from: midnight(now, DAYS[range] - 1), to: now + 60_000 });

/// The drawn window and its axis. Today runs from the hour of the first run (at least two hours back) to two hours
/// after now, within the day; 7 and 30 days end at the next midnight, ticks at midnights.
export function span(range: Range, now: number, first: number | null) {
  if (range === "today") {
    const day = midnight(now);
    const from = Math.max(day, floorHour(Math.min(first ?? now, now - 2 * HOUR)));
    const to = Math.min(midnight(now, -1), floorHour(now) + 2 * HOUR);
    const step = (to - from) / HOUR > 12 ? 2 : 1;
    const ticks = [];
    for (let t = from; t <= to; t += step * HOUR) ticks.push({ at: t, label: String(new Date(t).getHours()).padStart(2, "0") });
    return { from, to, ticks };
  }
  const n = DAYS[range];
  const from = midnight(now, n - 1);
  const ticks = Array.from({ length: n + 1 }, (_, i) => midnight(now, n - 1 - i))
    .map((at, i) => ({ at, label: range === "7d" ? new Date(at).toLocaleDateString("en-US", { weekday: "short" }) : i % 5 ? "" : new Date(at).toLocaleDateString("en-GB", { day: "numeric", month: "short" }) }))
    .filter((t) => t.label);
  return { from, to: midnight(now, -1), ticks };
}

/// Left and width in % of the window, or null when the stretch lies outside it.
export function place(start: number, end: number, from: number, to: number) {
  const s = Math.max(start, from), e = Math.min(end, to);
  if (s >= to || e < from) return null;
  const width = Math.max(MIN_WIDTH, ((e - s) / (to - from)) * 100);
  return { left: Math.min(((s - from) / (to - from)) * 100, 100 - width), width };
}

/// Ended neither well nor badly (the worker's retry streak skips them too): a stop, a restart, a limit.
const NEUTRAL = ["stopped", "interrupted", "rate_limited", "credit_exhausted", "resume_failed"];

/// A run's colour and where its bar ends: a run waiting for a person is one hatched bar until the answer (or now).
export function bar(r: TlRun, now: number): { state: "done" | "run" | "wait" | "fail" | "stop"; end: number } {
  if (r.status === "running") return { state: "run", end: now };
  if (r.outcome === "waiting_human") return { state: "wait", end: r.wait_end_ms ?? now };
  const state = r.outcome === "success" ? "done" : NEUTRAL.includes(r.outcome ?? "") ? "stop" : "fail";
  return { state, end: r.ended_ms ?? r.started_ms };
}

/// One lane per agent and per person, agents first; runs of an agent not in the list (deleted) get a lane of their own.
export function lanes(agents: { id: string; name: string }[], people: { id: string; name: string }[], runs: TlRun[], decisions: TlDecision[]): Lane[] {
  const known = new Set(agents.map((a) => a.id));
  const gone = [...new Set(runs.map((r) => r.agent_id).filter((id) => !known.has(id)))].map((id) => ({ id, name: "an agent" }));
  return [
    ...[...agents, ...gone].map((a) => ({ ...a, agent: true, runs: runs.filter((r) => r.agent_id === a.id), marks: [] })),
    ...people.map((p) => ({ ...p, agent: false, runs: [], marks: decisions.filter((d) => d.user_id === p.id) })),
  ];
}

const VERBS: Record<string, [string, string]> = {
  approval: ["allowed a tool", "denied a tool"], plan: ["approved a plan", "rejected a plan"],
  mail: ["sent a mail", "discarded a mail"], proposal: ["applied an agent change", "rejected an agent change"],
  gate: ["allowed a gate request", "refused a gate request"], review: ["passed on a delivery", "held back a delivery"],
};
export const decisionText = (d: TlDecision) =>
  d.kind === "answer" ? "answered a question" : d.kind === "question" ? "was asked a question, still open," : VERBS[d.kind]?.[d.ok ? 0 : 1] ?? d.kind;

const STATE_TEXT = { done: "done", run: "running", wait: "waiting for a person", fail: "failed", stop: "ended" };

/// Runs as bars per agent, people's decisions as marks, a now line; clicking a bar opens the run's protocol.
export function Timeline({ agents, people, title }: { agents: { id: string; name: string }[]; people: { id: string; name: string }[]; title: (task: string) => string | undefined }) {
  const [range, setRange] = useState<Range>("today");
  const { data, error } = usePoll(() => {
    const s = loadSpan(range, Date.now());
    return co("GET", `/timeline?from=${s.from}&to=${s.to}`) as Promise<{ runs: TlRun[]; decisions: TlDecision[] }>;
  }, 30_000, [range]);
  const now = Date.now();
  const first = data?.runs.length ? Math.min(...data.runs.map((r) => r.started_ms)) : null;
  const { from, to, ticks } = span(range, now, first);
  // Today shows times alone, unless the moment lies before the window (an old open question).
  const time = (ms: number) => new Date(ms).toLocaleString(undefined, range === "today" && ms >= from ? { timeStyle: "short" } : { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
  const clock = (ms: number) => new Date(ms).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
  const nowAt = place(now, now, from, to)?.left;
  const nowLine = nowAt !== undefined && <span className="tl-now" style={{ left: `${nowAt}%` }} aria-hidden="true" />;
  const heading = range === "today" ? `timeline · ${clock(from)}–${clock(to)}` : `timeline · ${DAYS[range]} days`;

  const runBar = (r: TlRun, lane: Lane, i: number) => {
    const { state, end } = bar(r, now);
    const at = place(r.started_ms, end, from, to);
    if (!at) return null;
    const name = r.task_id ? title(r.task_id) ?? "a task" : r.kind === "chat" ? (r.chat_id ? "chat" : "a chat") : "a run";
    const text = `${name}${state === "fail" ? " ✕" : state === "wait" && r.wait_end_ms === null ? " · waits" : ""}`;
    const label = `${lane.name}: ${name} · ${state === "fail" || state === "stop" ? (r.outcome ?? STATE_TEXT[state]).replace(/_/g, " ") : STATE_TEXT[state]} · ${time(r.started_ms)}–${state === "run" || (state === "wait" && r.wait_end_ms === null) ? "now" : time(end)}`;
    const url = r.task_id && r.run_id ? href({ view: "task", id: r.task_id, run: r.run_id }) : r.chat_id ? href({ view: "chat", id: r.chat_id }) : null;
    const props = { className: `tl-seg ${state}${at.width < 3 ? " thin" : ""}`, style: { left: `${at.left}%`, width: `${at.width}%` }, title: label, "aria-label": label };
    return url ? <a key={r.run_id ?? i} href={url} {...props}>{text}</a> : <span key={i} role="img" {...props}>{text}</span>;
  };
  const mark = (d: TlDecision, lane: Lane, i: number) => {
    // An open question asked before the window sits at its left edge: it still waits.
    const ts = d.kind === "question" ? Math.max(d.ts_ms, from) : d.ts_ms;
    const at = place(ts, ts, from, to);
    if (!at) return null;
    const label = `${time(d.ts_ms)} ${lane.name} ${decisionText(d)}${d.task_id ? ` on ${title(d.task_id) ?? "a task"}` : ""}`;
    const props = { className: d.kind === "question" ? "tl-mark ask" : "tl-mark", style: { left: `${at.left}%` }, title: label, "aria-label": label };
    return d.task_id ? <a key={i} href={href({ view: "task", id: d.task_id })} {...props} /> : <span key={i} role="img" {...props} />;
  };

  return (
    <Pane name="timeline" title={heading} className="full"
      aside={<Segmented label="Range" hideLabel value={range} options={RANGES} onChange={(v) => setRange(v as Range)} />}>
      <ErrorLine error={error} />
      {!data ? <p className="muted">Loading…</p> : (
        <div className="tl-scroll">
          <div className="tl">
            <span />
            <div className="tl-axis" aria-hidden="true">
              {ticks.map((t, i) => {
                const left = ((t.at - from) / (to - from)) * 100;
                // The now label takes the place of a tick right next to it.
                if (nowAt !== undefined && Math.abs(left - nowAt) < 3) return null;
                return <span key={t.at} className={i === 0 ? "start" : i === ticks.length - 1 ? "end" : undefined} style={{ left: `${left}%` }}>{t.label}</span>;
              })}
              {nowAt !== undefined && <span className={nowAt > 90 ? "tl-nowlab flip" : "tl-nowlab"} style={{ left: `${nowAt}%` }}>now</span>}
            </div>
            {lanes(agents, people, data.runs, data.decisions).map((l) => (
              <div key={`${l.agent}:${l.id}`} className="tl-row">
                <span className="tl-who"><Avatar name={l.name} agent={l.agent} size={18} /><span>{l.name}</span></span>
                <div className="tl-lane">
                  {l.runs.map((r, i) => runBar(r, l, i))}
                  {l.marks.map((d, i) => mark(d, l, i))}
                  {nowLine}
                </div>
              </div>
            ))}
          </div>
        </div>
      )}
      <div className="tl-key">
        <span><span className="tl-sw done" />done</span>
        <span><span className="tl-sw run" />running</span>
        <span><span className="tl-sw wait" />waiting for a person</span>
        <span><span className="tl-sw fail" />failed</span>
        <span><span className="tl-sw stop" />stopped, interrupted</span>
        <span>◆ decision by a person</span>
        <span><span className="tl-ask">◆</span> open question</span>
        <span className="dim">click a bar → run protocol</span>
      </div>
    </Pane>
  );
}
