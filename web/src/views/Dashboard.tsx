import { useState } from "react";
import { co, getLive, type LiveRun, type Member, type Task } from "../api";
import { inMine } from "../board";
import { focusIn, useHotkeys } from "../hotkeys";
import { href } from "../router";
import { usePoll } from "../poll";
import { Empty, ErrorLine, Pane, Spinner, useShell, when } from "./common";
import { fyi, forMe, loadInbox, type Entry } from "./Inbox";
import { percent, thisMonth, tok, usd, type Budget, type Report } from "./Costs";
import type { AuditEntry } from "./company/model";
import { Timeline } from "./Timeline";
import "./Dashboard.css";

/// A queued run (`/queue`); run and task are null when the reader may not see them (someone else's chat).
export interface Queued { agent_id: string; kind: "task" | "chat"; trigger: string; created_ms: number; not_before_ms: number; run_id: string | null; task_id: string | null; waiting_for_hosts?: string[]; waiting_for_runner?: string }

/// Why a queued run has not started. The agent's own running run comes before the host: it may be what keeps the host busy.
export const queueReason = (q: Queued, s: { paused: Set<string>; busy: Set<string>; now: number; name: (id: string) => string }) =>
  s.paused.has(q.agent_id) ? "agent paused"
    : q.not_before_ms > s.now ? `retry at ${when(q.not_before_ms)}`
    : s.busy.has(q.agent_id) ? `waits for ${s.name(q.agent_id)}'s current run`
    : q.waiting_for_hosts?.length ? `waiting for host ${q.waiting_for_hosts.join(", ")}`
    : q.waiting_for_runner ? `waiting for runner ${q.waiting_for_runner}`
    : "starts soon";

/// "now", "12 min", "1 h 05", "3 d": how long ago, short enough for a phone row.
export function ago(ms: number, now: number): string {
  const m = Math.max(0, Math.floor((now - ms) / 60_000));
  if (m < 1) return "now";
  if (m < 60) return `${m} min`;
  if (m < 1440) return `${Math.floor(m / 60)} h${m % 60 ? ` ${String(m % 60).padStart(2, "0")}` : ""}`;
  return `${Math.floor(m / 1440)} d`;
}

/// "31.0k tokens · last: Bash(df -h)": what a running run has done so far.
export const progress = (r: LiveRun) =>
  [r.tokens !== null ? `${tok(r.tokens)} tokens` : "", r.tool ? `last: ${r.tool}` : ""].filter(Boolean).join(" · ");

/// "blocks 2 more tasks", or nothing.
const blocksText = (n: number) => (n ? `blocks ${n} more task${n === 1 ? "" : "s"}` : "");

/// Failed or failing runs and refused credentials: the inbox shows them, the dashboard counts them apart.
export const isFailed = (e: Entry) => /^(run_|auth_failure$|credential_exhausted$)/.test(e.kind);

export interface Row {
  id: string;
  tone: "warn" | "danger" | "vio";
  chip: string;
  title: string;
  href: string;
  sub: string;
  /// Null: no moment (a budget is about this month).
  ms: number | null;
  action?: { text: string; href: string };
}

/// What the dashboard counts and lists, from the inbox, the visible tasks and the budgets. A person sees
/// the entries of the Inbox (theirs, and their departments'); tasks follow the same department rule.
export function overview(d: { entries: Entry[]; tasks: Map<string, Task>; own: string[]; budgets: Budget[] }, now: number) {
  const mine = forMe(d.entries, d.tasks, d.own, false);
  const failing = mine.filter(isFailed);
  const waiting = mine.filter((e) => !fyi(e) && !isFailed(e));
  const tasks = [...d.tasks.values()].filter((t) => inMine(t.department_id, d.own, false));
  // Blocked with nothing in the inbox about it (a cancelled dependency, a stopped run): stuck.
  const explained = new Set(d.entries.map((e) => e.task));
  const stuck = tasks.filter((t) => t.status === "blocked" && !explained.has(t.id));
  const midnight = new Date(now);
  midnight.setHours(0, 0, 0, 0);
  // shortcut: a task's last change stands in for when it was done, so editing a done task counts it today again; a done timestamp on tasks would fix it.
  const done = tasks.filter((t) => t.status === "done" && t.updated_ms >= midnight.getTime()).sort((a, b) => b.updated_ms - a.updated_ms);
  const hot = d.budgets.filter((b) => percent(b.used, b.monthly_tokens) >= 80);
  // What the failed tasks hold up, each waiting task once.
  const blocked = new Set(failing.flatMap((e) => (e.task && d.tasks.get(e.task)?.blocks) || []));

  const taskUrl = (id: string) => href({ view: "task", id });
  const entryRow = (e: Entry): Row => {
    const task = e.task ? d.tasks.get(e.task) : undefined;
    const url = e.task ? taskUrl(e.task) : href({ view: "inbox" });
    const action = isFailed(e) ? (e.task ? { text: "open run", href: url } : undefined)
      : e.kind === "question" && e.task ? { text: "answer", href: url }
      : e.kind === "handover" ? { text: "assign", href: url }
      : e.decide ? { text: "review", href: href({ view: "inbox" }) }
      : undefined;
    // The sender once: inbox texts often start with it ("scout asks: …").
    const sub = !task ? e.from ?? "" : e.from && !e.title.startsWith(e.from) ? `${e.from} · ${e.title}` : e.title;
    const blocks = isFailed(e) ? blocksText(task?.blocks?.length ?? 0) : "";
    return {
      id: e.id, tone: isFailed(e) ? "danger" : e.kind === "question" || e.kind === "handover" ? "warn" : "vio", chip: e.label,
      title: task?.title ?? e.title, href: url, sub: [sub, blocks].filter(Boolean).join(" · "), ms: e.ms || null, action,
    };
  };
  const rows: Row[] = [
    ...[...failing, ...waiting].map(entryRow),
    ...stuck.map((t): Row => ({ id: `stuck:${t.id}`, tone: "warn", chip: "blocked", title: t.title, href: taskUrl(t.id), sub: "nothing in the inbox says why · open the task", ms: t.updated_ms })),
  ].sort((a, b) => (b.ms ?? 0) - (a.ms ?? 0));
  for (const b of hot) {
    const pct = percent(b.used, b.monthly_tokens);
    rows.push({
      id: `budget:${b.scope}/${b.id}`, tone: pct >= 100 ? "danger" : "warn", chip: `budget ${pct} %`, title: budgetName(b), href: href({ view: "costs" }),
      sub: `${tok(b.used)} of ${tok(b.monthly_tokens)} tokens · runs stop at 100 %`, ms: null,
    });
  }
  return { waiting, failing, stuck, done, rows, blocked };
}

export const budgetName = (b: Budget) => (b.scope === "company" ? "company" : `${b.scope} ${b.name ?? b.id.slice(-6)}`);

/// Today the time, otherwise the day ("16 Nov").
const stamp = (ms: number, now: number) =>
  new Date(ms).toDateString() === new Date(now).toDateString()
    ? new Date(ms).toLocaleTimeString(undefined, { timeStyle: "short" })
    : new Date(ms).toLocaleDateString(undefined, { day: "numeric", month: "short" });

/// The company at a glance: counts, what needs a person, budgets, running and queued runs, the latest audit entries (admins), the timeline.
export function Dashboard() {
  const { role, own, agents } = useShell();
  // The attention row j/k stand on: kept by id, so a refresh that adds rows does not move it.
  const [curId, setCurId] = useState<string | null>(null);
  const admin = role === "admin";
  const { data, error } = usePoll(async () => {
    const [inbox, live, queue, usage, members, audit] = await Promise.all([
      loadInbox(),
      getLive(),
      co("GET", "/queue") as Promise<Queued[]>,
      co("GET", `/usage?month=${thisMonth()}`) as Promise<Report>,
      (co("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
      // The audit log is for admins only, as on its own page.
      admin ? (co("GET", `/audit?before=${Number.MAX_SAFE_INTEGER}`) as Promise<AuditEntry[]>).catch(() => null) : Promise.resolve(null),
    ]);
    return { inbox, live, queue, usage, members, audit };
  }, 10_000, [admin]);
  const now = Date.now();
  const names = new Map<string, string>([
    ...agents.map((a) => [a.id, a.name] as const),
    ...(data?.members ?? []).map((m) => [m.user_id, m.name] as const),
  ]);
  const agentName = (id: string) => names.get(id) ?? "an agent";
  const paused = new Set(agents.filter((a) => a.paused).map((a) => a.id));
  const head = new Date(now).toLocaleString(undefined, { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
  const o = overview({ entries: data?.inbox.entries ?? [], tasks: data?.inbox.tasks ?? new Map(), own, budgets: data?.usage.budgets ?? [] }, now);
  const rows = o.rows;
  const at = Math.max(0, rows.findIndex((r) => r.id === curId));
  const cur = rows[at];
  const move = (dir: number) => {
    const next = rows[Math.max(0, Math.min(rows.length - 1, at + dir))];
    if (!next) return;
    setCurId(next.id);
    document.querySelector(`[data-row="${CSS.escape(next.id)}"]`)?.scrollIntoView({ block: "nearest" });
  };
  const timeline = () => {
    const p = document.querySelector<HTMLElement>('[data-pane="timeline"]');
    if (!p) return;
    p.scrollIntoView({ block: "start" });
    focusIn(p);
  };
  useHotkeys([
    { key: "j/k", text: "move", status: true, run: (k) => move(k === "j" ? 1 : -1) },
    { key: "enter", text: "open", status: true, run: () => { if (cur) location.hash = cur.href; } },
    // The current row's button: answer, open run, review or assign.
    ...(cur?.action ? [{ key: "a", text: cur.action.text, status: true, run: () => { if (cur.action) location.hash = cur.action.href; } }] : []),
    { key: "t", text: "timeline", status: true, run: timeline },
  ]);
  if (!data) {
    return <Pane title="dashboard" h1 className="full" aside={head}>{error ? <ErrorLine error={error} /> : <p className="muted">Loading…</p>}</Pane>;
  }
  const { inbox, live, queue, usage, audit, members } = data;
  const busy = new Set(live.map((r) => r.agent_id));
  const company = usage.budgets.find((b) => b.scope === "company");
  const total = usage.total ?? { tokens: 0, cost_usd: 0 };
  const oldest = Math.min(...o.waiting.map((e) => e.ms).filter(Boolean));
  const taskTitle = (id: string | null) => (id ? inbox.tasks.get(id)?.title ?? "a task" : null);

  const tile = (url: string, label: React.ReactNode, value: React.ReactNode, meta: string, tone = "") => (
    <a className={`d-tile${tone ? ` t-${tone}` : ""}`} href={url}>
      <span className={`d-lab ${tone}`}>{label}</span>
      <span className={`d-kv ${tone}`}>{value}</span>
      <span className="d-meta">{meta}</span>
    </a>
  );
  const runRow = (r: LiveRun) => {
    const title = taskTitle(r.task_id);
    const url = r.task_id ? href({ view: "task", id: r.task_id }) : null;
    return (
      <li key={`live:${r.agent_id}`} className="d-item">
        <span className="chip sky"><Spinner /> running</span>
        <div className="d-what">
          {url ? <a href={url}>{title}</a> : <span>{r.kind === "chat" ? "a chat" : "a run"}</span>}
          <span className="d-sub">{[agentName(r.agent_id), r.started_ms ? `since ${when(r.started_ms)}` : "", progress(r)].filter(Boolean).join(" · ")}</span>
        </div>
        {r.started_ms && <span className="d-when">{ago(r.started_ms, now)}</span>}
        {url && <a className="btn sm" href={url}>watch</a>}
      </li>
    );
  };
  const queuedRow = (q: Queued, i: number) => {
    const title = taskTitle(q.task_id);
    const why = queueReason(q, { paused, busy, now, name: agentName });
    return (
      <li key={`q:${q.run_id ?? i}`} className="d-item">
        <span className="chip sky">queued</span>
        <div className="d-what">
          {q.task_id ? <a href={href({ view: "task", id: q.task_id })}>{title}</a> : <span>{q.kind === "chat" ? "a chat" : "a run"}</span>}
          <span className="d-sub">{agentName(q.agent_id)} · {why}</span>
        </div>
        <span className="d-when">{ago(q.created_ms, now)}</span>
      </li>
    );
  };
  const auditText = (e: AuditEntry) => {
    const who = names.get(e.actor_id) ?? (e.actor_kind === "system" ? "system" : e.actor_kind === "agent" ? "an agent" : "someone");
    const target = names.get(e.target) ?? inbox.tasks.get(e.target)?.title ?? e.target;
    return <><b>{who}</b> {e.action.replace(/[._]/g, " ")} <span className="muted">{target}</span></>;
  };

  return (
    <>
      <Pane name="tiles" title="dashboard" h1 className="full" aside={`today · ${head}`}>
        <ErrorLine error={error} />
        <div className="d-tiles">
          {tile(href({ view: "agents" }), <><span className="d-dot" aria-hidden="true" />running</>, live.length,
            `+${queue.length} queued${live.length ? ` · ${[...busy].map(agentName).join(", ")} busy` : ""}`, live.length ? "sky" : "")}
          {tile(href({ view: "inbox" }), "◷ waiting for people", o.waiting.length, o.waiting.length && oldest < Infinity ? `oldest ${ago(oldest, now)}` : "nothing waits", o.waiting.length ? "warn" : "")}
          {tile(href({ view: "board" }), "✕ failed or stuck", o.failing.length + o.stuck.length,
            // What they hold up first: the tile cuts the line short.
            [blocksText(o.blocked.size), `${o.failing.length} failed run${o.failing.length === 1 ? "" : "s"}`, `${o.stuck.length} blocked`].filter(Boolean).join(" · "),
            o.failing.length + o.stuck.length ? "danger" : "")}
          {tile(href({ view: "board" }), <span className="ok">✓ done today</span>, o.done.length, o.done.map((t) => t.title).join(" · ") || "nothing yet")}
          {tile(href({ view: "costs" }), "tokens this month",
            company && company.monthly_tokens > 0 ? `${percent(company.used, company.monthly_tokens)} %` : tok(total.tokens),
            `${company && company.monthly_tokens > 0 ? `${tok(company.used)} of ${tok(company.monthly_tokens)}` : "no company budget"} · ~${usd(total.cost_usd)}`)}
        </div>
      </Pane>

      <Pane name="attention" title="needs attention" className="flush grow" aside={o.rows.length}>
        {o.rows.length ? (
          <ul className="d-list">
            {o.rows.map((r) => (
              <li key={r.id} className={r === cur ? "d-item cur" : "d-item"} data-row={r.id}>
                <span className={`chip ${r.tone}`}>{r.chip}</span>
                <div className="d-what"><a href={r.href}>{r.title}</a>{r.sub && <span className="d-sub">{r.sub}</span>}</div>
                <span className="d-when">{r.ms ? ago(r.ms, now) : "this month"}</span>
                {r.action && <a className="btn sm" href={r.action.href}>{r.action.text}</a>}
              </li>
            ))}
          </ul>
        ) : <Empty title="Nothing needs attention." hint="Questions, failed runs, blocked tasks and budgets over 80 % show up here." />}
      </Pane>

      <Pane name="budgets" title={`budgets · ${new Date(now).toLocaleDateString("en-US", { month: "long" })}`} className="side">
        {usage.budgets.length ? (
          <ul className="d-budgets">
            {usage.budgets.map((b) => {
              const pct = percent(b.used, b.monthly_tokens);
              const tone = pct >= 100 ? "danger" : pct >= 80 ? "warn" : "";
              return (
                <li key={`${b.scope}/${b.id}`} title={`${b.used.toLocaleString()} of ${b.monthly_tokens.toLocaleString()} tokens`}>
                  <div className="leader"><span className={tone}>{budgetName(b)}</span><span className="dots" aria-hidden="true" /><span className={`lv ${tone}`}>{pct} %</span></div>
                  <div className="d-bar" role="progressbar" aria-label={`Budget used: ${budgetName(b)}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.min(100, pct)}>
                    <div className={tone} style={{ width: `${Math.min(100, pct)}%` }} />
                  </div>
                </li>
              );
            })}
          </ul>
        ) : <p className="muted">No budgets set.</p>}
        <a className="d-more" href={href({ view: "costs" })}>→ costs</a>
      </Pane>

      <Pane name="running" title="running now" className="flush grow" aside={queue.length ? `${queue.length} queued` : undefined}>
        {live.length + queue.length ? (
          <ul className="d-list">{live.map(runRow)}{queue.map(queuedRow)}</ul>
        ) : <Empty title="No run is running or queued." />}
      </Pane>

      {audit && (
        <Pane name="recent" title="recent" className="side" aside={<a href={href({ view: "admin", section: "audit" })}>audit log →</a>}>
          {audit.length ? (
            <ul className="d-events">
              {audit.slice(0, 8).map((e) => (
                <li key={e.seq}><span className="d-tm">{stamp(e.ts_ms, now)}</span><span className="d-tx">{auditText(e)}</span></li>
              ))}
            </ul>
          ) : <p className="muted">No entries yet.</p>}
        </Pane>
      )}

      <Timeline agents={agents} people={members.map((m) => ({ id: m.user_id, name: m.name }))} title={(id) => inbox.tasks.get(id)?.title} />
    </>
  );
}
