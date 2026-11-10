import { useEffect, useRef, useState, type CSSProperties } from "react";
import { co, type Agent, type Member, type Project, type Task } from "../api";
import { useHotkeys } from "../hotkeys";
import { clampCursor, COLUMNS, dueState, groupByStatus, inMine, label, matches, moveCursor } from "../board";
import { href } from "../router";
import { usePoll } from "../poll";
import { Avatar, ErrorLine, Pane, useAction, useDraft, useShell, useToast } from "./common";

export const STATUSES = ["open", "in_progress", "in_review", "blocked", "done", "cancelled"];

const DOT: Record<string, string> = { in_progress: "sky", in_review: "vio", blocked: "warn" };
const PRIO: Record<string, [string, string]> = { urgent: ["!!", "warn"], high: ["!", "vio"], normal: ["·", "muted"], low: ["↓", "muted"] };

/// Kanban in one pane: a card cursor (h/j/k/l), H/L or drag to move a card, a filter; one column at a time on phones.
export function Board() {
  const call = co;
  const { newTask, own } = useShell();
  const [all, setAll] = useState(false);
  const toast = useToast();
  const [showCancelled, setShowCancelled] = useState(false);
  const [project, setProject] = useState("");
  const [q, setQ] = useDraft(`board-filter`);
  const { data, error, reload } = usePoll(
    async () => {
      const [tasks, agents, members, projects] = await Promise.all([
        call("GET", project ? `/tasks?project_id=${encodeURIComponent(project)}` : "/tasks") as Promise<Task[]>,
        call("GET", "/agents") as Promise<Agent[]>,
        (call("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
        (call("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
      ]);
      return { tasks, agents, members, projects };
    },
    10_000,
    [project],
  );
  const names = new Map(data?.agents.map((a) => [a.id, a.name]));
  const people = new Map(data?.members.map((m) => [m.user_id, m.name]));
  const who = (t: Task) =>
    t.assignee_agent_id ? names.get(t.assignee_agent_id) ?? "agent" : t.assignee_user_id ? people.get(t.assignee_user_id) ?? "person" : "unassigned";

  // A moved card shows in its new column at once; the entry goes when the reload after the PATCH is in.
  const [moved, setMoved] = useState<Record<string, string>>({});
  const tasks = (data?.tasks ?? []).map((t) => (moved[t.id] ? { ...t, status: moved[t.id] } : t)).filter((t) => inMine(t.department_id, own, all) && matches(t, who(t), q));
  const cols = groupByStatus(tasks, showCancelled);
  const columns = [...COLUMNS, ...(showCancelled ? ["cancelled"] : [])];
  const sizes = columns.map((c) => cols[c].length);

  // The cursor follows its card; when the card is gone (filtered, deleted) the one now at its place is selected.
  const [sel, setSel] = useState<{ id: string | null; c: number; r: number }>({ id: null, c: 0, r: 0 });
  const found = columns.findIndex((c) => cols[c].some((t) => t.id === sel.id));
  const pos = found >= 0 ? { c: found, r: cols[columns[found]].findIndex((t) => t.id === sel.id) } : clampCursor(sizes, sel);
  const cur: Task | null = cols[columns[pos.c]]?.[pos.r] ?? null;
  const focusCard = useRef(false);
  useEffect(() => {
    if (!focusCard.current) return;
    focusCard.current = false;
    if (cur) document.querySelector<HTMLElement>(`[data-card="${CSS.escape(cur.id)}"]`)?.focus();
  });
  const pick = (c: number, r: number, focus: boolean) => {
    const t = cols[columns[c]]?.[r];
    if (!t) return;
    setSel({ id: t.id, c, r });
    focusCard.current = focus;
  };

  const act = useAction();
  const move = (t: Task, status: string, undo = true) => {
    const was = t.status;
    if (was === status) return;
    // The card remounts in its new column: keep the focus on it when it had it.
    focusCard.current = !!document.activeElement?.closest("[data-card]");
    setMoved((m) => ({ ...m, [t.id]: status }));
    setSel({ id: t.id, c: columns.indexOf(status), r: 0 });
    const forget = () => setMoved(({ [t.id]: _, ...m }) => m);
    act.run(() => call("PATCH", `/tasks/${t.id}`, { status }), reload).finally(forget);
    if (undo) toast(`Moved to ${label(status)}: ${t.title}`, () => move({ ...t, status }, was, false));
  };
  const shift = (dir: number) => {
    if (!cur) return toast("No card to move.");
    const to = columns[pos.c + dir];
    if (!to) return toast("No column on that side.");
    move(cur, to);
  };

  // Column a dragged card is over, for the drop highlight.
  const [over, setOver] = useState<string | null>(null);
  const drop = (e: React.DragEvent, status: string) => {
    e.preventDefault();
    setOver(null);
    const t = tasks.find((x) => x.id === e.dataTransfer.getData("text/plain"));
    if (t) move(t, status);
  };

  // Phones: the strip marks the column in view and jumps to a column on tap.
  const scroller = useRef<HTMLDivElement>(null);
  const strip = useRef<HTMLDivElement>(null);
  const [inView, setInView] = useState(0);
  const kcols = () => [...(scroller.current?.querySelectorAll<HTMLElement>(".kcol") ?? [])];
  const onScroll = () => {
    const sc = scroller.current!;
    const dist = kcols().map((c) => Math.abs(c.offsetLeft - sc.scrollLeft));
    setInView(dist.indexOf(Math.min(...dist)));
  };
  useEffect(() => {
    const s = strip.current;
    const b = s?.children[inView] as HTMLElement | undefined;
    if (s && b) s.scrollLeft = b.offsetLeft - (s.clientWidth - b.offsetWidth) / 2;
  }, [inView]);

  const filter = useRef<HTMLInputElement>(null);
  useHotkeys([
    { key: "h/l", text: "column", status: true, run: (k) => { const p = moveCursor(sizes, pos, k === "l" ? 1 : -1, 0); pick(p.c, p.r, true); } },
    { key: "j/k", text: "card", status: true, run: (k) => { const p = moveCursor(sizes, pos, 0, k === "j" ? 1 : -1); pick(p.c, p.r, true); } },
    { key: "H/L", text: "move card", status: true, run: (k: string) => shift(k === "L" ? 1 : -1) },
    { key: "enter", text: "open", status: true, run: () => { if (cur) location.hash = href({ view: "task", id: cur.id }); } },
    { key: "/", text: "filter", status: true, run: () => filter.current?.focus() },
    { key: "n", text: "new task", status: true, run: () => newTask(project) },
  ]);

  const card = (t: Task, c: number, r: number) => {
    const [glyph, tone] = PRIO[t.priority] ?? PRIO.normal;
    const due = dueState(t);
    const name = who(t);
    return (
      <a key={t.id} className="kcard" href={href({ view: "task", id: t.id })} data-card={t.id} aria-current={t === cur}
        draggable onDragStart={(e) => e.dataTransfer.setData("text/plain", t.id)} onFocus={() => setSel({ id: t.id, c, r })}>
        <span className="row">
          <span className={tone} aria-hidden="true">{glyph}</span>
          <span className="sr">{t.priority} priority,</span>
          <span className="fill">{t.title}</span>
        </span>
        <span className="row muted">
          {t.assignee_agent_id || t.assignee_user_id ? <Avatar name={name} agent={!!t.assignee_agent_id} size={16} /> : null}
          <span className="fill">{name}</span>
          {t.due_ms && (due
            ? <span className="warn">{due === "today" ? "due today" : `overdue · ${new Date(t.due_ms).toLocaleDateString()}`}</span>
            : <span>due {new Date(t.due_ms).toLocaleDateString()}</span>)}
        </span>
        {(t.held || t.labels.length > 0) && (
          <span className="row wrap muted ktags">
            {t.held && <span className="warn">awaiting approval</span>}
            {t.labels.map((l) => <span key={l}>#{l}</span>)}
          </span>
        )}
      </a>
    );
  };

  return (
    <Pane name="board" h1 title={`board${data ? ` · ${tasks.length} tasks` : ""}`} className="flush full">
      <div className="tools">
        <input ref={filter} className="kfilter" type="search" value={q} placeholder="filter: title, @who, #label" autoComplete="off" spellCheck={false}
          aria-label="Filter tasks: words match title, assignee or labels; @name the assignee, #label a label"
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              if (cur) pick(pos.c, pos.r, true);
              else toast("No task matches the filter.");
            }
            if (e.key === "Escape" && q) setQ("");
          }} />
        {(data?.projects.length ?? 0) > 0 && (
          <select aria-label="Project" value={project} onChange={(e) => setProject(e.target.value)}>
            <option value="">all projects</option>
            {data?.projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        )}
        {own.length > 0 && (
          <label className="inline">
            <input type="checkbox" checked={all} onChange={(e) => setAll(e.target.checked)} /> All departments
          </label>
        )}
        <label className="inline">
          <input type="checkbox" checked={showCancelled} onChange={(e) => setShowCancelled(e.target.checked)} /> Show cancelled
        </label>
        <span className="fhint">drag a card, or H/L · / filter · n new</span>
      </div>
      <ErrorLine error={error ?? act.error} />
      <div className="kjump" role="group" aria-label="Jump to a column" ref={strip}>
        {columns.map((c, i) => (
          <button key={c} type="button" aria-current={i === inView} onClick={() => scroller.current?.scrollTo({ left: kcols()[i]?.offsetLeft ?? 0 })}>
            {label(c)} <span className="muted">{sizes[i]}</span>
          </button>
        ))}
      </div>
      <div className="kscroll" ref={scroller} onScroll={onScroll}>
        <div className="kanban" style={{ "--cols": columns.length } as CSSProperties}>
          {columns.map((c, ci) => (
            <section key={c} className={over === c ? "kcol over" : "kcol"} aria-label={label(c)} data-status={c}
              onDragOver={(e) => { e.preventDefault(); setOver(c); }}
              onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node)) setOver(null); }}
              onDrop={(e) => drop(e, c)}>
              <h2><span className={DOT[c] ?? "muted"} aria-hidden="true">●</span> {label(c)} <span className="muted">{sizes[ci]}</span></h2>
              {sizes[ci] ? cols[c].map((t, ri) => card(t, ci, ri)) : <p className="kempty muted">{data ? "No tasks" : "…"}</p>}
            </section>
          ))}
        </div>
      </div>
    </Pane>
  );
}

/// "a, b,,c " → ["a", "b", "c"]
export const splitLabels = (s: string) => s.split(",").map((l) => l.trim()).filter(Boolean);
