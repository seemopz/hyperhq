import { useEffect, useRef, useState, type CSSProperties } from "react";
import { co, type Agent, type Member, type Project, type Task } from "../api";
import { useHotkeys } from "../hotkeys";
import { activity, clampCursor, COLUMNS, dueState, groupByStatus, inMine, label, loadBoardPrefs, matches, moveCursor, saveBoardPrefs, sortList, SORTS, type BoardView } from "../board";
import { href } from "../router";
import { usePoll } from "../poll";
import { Avatar, Button, ErrorLine, Pane, useAction, useDraft, useShell, useToast, when } from "./common";
import { Segmented } from "./AgentEditor";

export const STATUSES = ["open", "in_progress", "in_review", "blocked", "done", "cancelled"];

const PRIO: Record<string, [string, string]> = { urgent: ["!!", "warn"], high: ["!", "vio"], normal: ["·", "muted"], low: ["↓", "muted"] };

/// Kanban in one pane: a card cursor (h/j/k/l), H/L or drag to move a card, a filter; one column at a time on phones.
/// `v` switches to a list, newest activity first by default, with what the reader has not seen yet marked unread.
export function Board() {
  const call = co;
  const { newTask, own } = useShell();
  const [all, setAll] = useState(false);
  const toast = useToast();
  const [showCancelled, setShowCancelled] = useState(false);
  const [project, setProject] = useState("");
  const [q, setQ] = useDraft(`board-filter`);
  const [prefs, setPrefsState] = useState(loadBoardPrefs);
  const setPrefs = (p: Partial<typeof prefs>) => {
    const next = { ...prefs, ...p };
    setPrefsState(next);
    saveBoardPrefs(next);
  };
  const setView = (view: BoardView) => setPrefs({ view });
  const [unreadOnly, setUnreadOnly] = useState(false);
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
  // The same for read marks: a row shows as read or unread at once, until the reload is in.
  const [marks, setMarks] = useState<Record<string, boolean>>({});
  const tasks = (data?.tasks ?? [])
    .map((t) => ({ ...t, ...(moved[t.id] ? { status: moved[t.id] } : {}), ...(t.id in marks ? { unread: marks[t.id] } : {}) }))
    .filter((t) => inMine(t.department_id, own, all) && matches(t, who(t), q));
  const unreadCount = tasks.filter((t) => t.unread && (showCancelled || t.status !== "cancelled")).length;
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

  // List view: one cursor row that follows its task like the card cursor.
  const rows = sortList(tasks.filter((t) => (showCancelled || t.status !== "cancelled") && (!unreadOnly || t.unread)), prefs.sort);
  const [lsel, setLsel] = useState<{ id: string | null; r: number }>({ id: null, r: 0 });
  const lfound = rows.findIndex((t) => t.id === lsel.id);
  const lpos = lfound >= 0 ? lfound : Math.max(0, Math.min(rows.length - 1, lsel.r));
  const lcur: Task | null = rows[lpos] ?? null;
  const pickRow = (r: number) => {
    const t = rows[Math.max(0, Math.min(rows.length - 1, r))];
    if (!t) return;
    setLsel({ id: t.id, r });
    document.querySelector<HTMLElement>(`[data-row="${CSS.escape(t.id)}"]`)?.focus();
  };

  const act = useAction();
  /// Marks tasks read or unread for the reader; opening a task marks it read by itself.
  const mark = (ids: string[], read: boolean) => {
    if (!ids.length) return;
    setMarks((m) => ({ ...m, ...Object.fromEntries(ids.map((id) => [id, !read])) }));
    const forget = () => setMarks((m) => Object.fromEntries(Object.entries(m).filter(([id]) => !ids.includes(id))));
    act.run(() => call("POST", "/tasks/read", { ids, read }), reload).finally(forget);
  };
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
  const common = [
    { key: "/", text: "filter", status: true, run: () => filter.current?.focus() },
    { key: "n", text: "new task", status: true, run: () => newTask(project) },
    { key: "v", text: prefs.view === "list" ? "board view" : "list view", status: true, run: () => setView(prefs.view === "list" ? "board" : "list") },
  ];
  useHotkeys(prefs.view === "list" ? [
    { key: "j/k", text: "task", status: true, run: (k) => pickRow(lpos + (k === "j" ? 1 : -1)) },
    { key: "enter", text: "open", status: true, run: () => { if (lcur) location.hash = href({ view: "task", id: lcur.id }); } },
    { key: "u", text: "read / unread", status: true, run: () => { if (lcur) mark([lcur.id], !!lcur.unread); else toast("No task selected."); } },
    ...common,
  ] : [
    { key: "h/l", text: "column", status: true, run: (k) => { const p = moveCursor(sizes, pos, k === "l" ? 1 : -1, 0); pick(p.c, p.r, true); } },
    { key: "j/k", text: "card", status: true, run: (k) => { const p = moveCursor(sizes, pos, 0, k === "j" ? 1 : -1); pick(p.c, p.r, true); } },
    { key: "H/L", text: "move card", status: true, run: (k: string) => shift(k === "L" ? 1 : -1) },
    { key: "enter", text: "open", status: true, run: () => { if (cur) location.hash = href({ view: "task", id: cur.id }); } },
    ...common,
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
          {t.unread && <span className="unread-dot" title="Unread"><span className="sr">unread</span></span>}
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

  // One list row: the dot marks it unread (a click toggles), the title opens the task.
  const row = (t: Task, r: number) => {
    const [glyph, tone] = PRIO[t.priority] ?? PRIO.normal;
    const due = dueState(t);
    const name = who(t);
    return (
      <div key={t.id} role="listitem" className={t.unread ? "item brow unread" : "item brow"} aria-current={t === lcur} data-status={t.status}>
        <button type="button" className="bread" aria-label={t.unread ? `Mark read: ${t.title}` : `Mark unread: ${t.title}`}
          title={t.unread ? "Unread – mark read (u)" : "Read – mark unread (u)"} onClick={() => mark([t.id], !!t.unread)}>
          <span aria-hidden="true">{t.unread ? "●" : "○"}</span>
        </button>
        <span className={tone} aria-hidden="true">{glyph}</span>
        <span className="btext">
          <a className="btitle" href={href({ view: "task", id: t.id })} data-row={t.id} onFocus={() => setLsel({ id: t.id, r })}>
            {t.unread && <span className="sr">Unread: </span>}{t.title}<span className="sr">, {t.priority} priority</span>
          </a>
          <span className="bmeta muted">
            <span className="bst">{label(t.status)}</span>
            <span className="bwho">
              {t.assignee_agent_id || t.assignee_user_id ? <Avatar name={name} agent={!!t.assignee_agent_id} size={16} /> : null}
              {name}
            </span>
            {t.due_ms && (due
              ? <span className="warn">{due === "today" ? "due today" : `overdue · ${new Date(t.due_ms).toLocaleDateString()}`}</span>
              : <span>due {new Date(t.due_ms).toLocaleDateString()}</span>)}
            {t.held && <span className="warn">awaiting approval</span>}
            {t.labels.map((l) => <span key={l}>#{l}</span>)}
          </span>
        </span>
        <time className="bwhen muted" dateTime={new Date(activity(t)).toISOString()} title={`Last activity ${new Date(activity(t)).toLocaleString()}`}>
          {when(activity(t))}
        </time>
      </div>
    );
  };
  const list = prefs.view === "list";

  return (
    <Pane name="board" h1 title={`${list ? "tasks" : "board"}${data ? ` · ${tasks.length} tasks${unreadCount ? ` · ${unreadCount} unread` : ""}` : ""}`} className="flush full">
      <div className="tools">
        <Segmented label="View" hideLabel value={prefs.view} options={[["board", "board"], ["list", "list"]]} onChange={(v) => setView(v as BoardView)} />
        <input ref={filter} className="kfilter" type="search" value={q} placeholder="filter: title, @who, #label" autoComplete="off" spellCheck={false}
          aria-label="Filter tasks: words match title, assignee or labels; @name the assignee, #label a label"
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              if (list ? lcur : cur) {
                if (list) pickRow(lpos);
                else pick(pos.c, pos.r, true);
              }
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
        {list && (
          <>
            <label className="inline">
              Sort{" "}
              <select value={prefs.sort} onChange={(e) => setPrefs({ sort: e.target.value })}>
                {SORTS.map(([v, text]) => <option key={v} value={v}>{text}</option>)}
              </select>
            </label>
            <label className="inline">
              <input type="checkbox" checked={unreadOnly} onChange={(e) => setUnreadOnly(e.target.checked)} /> Unread only
            </label>
            <Button size="sm" disabled={!unreadCount} onClick={() => mark(tasks.filter((t) => t.unread && (showCancelled || t.status !== "cancelled")).map((t) => t.id), true)}>
              Mark all read
            </Button>
          </>
        )}
        <span className="fhint">{list ? "j/k · u read/unread · v board" : "drag a card, or H/L · v list"} · / filter · n new</span>
      </div>
      <ErrorLine error={error ?? act.error} />
      {list ? (
        rows.length
          ? <div className="list blist" role="list" aria-label="Tasks">{rows.map(row)}</div>
          : <p className="kempty muted">{!data ? "…" : unreadOnly ? "Nothing unread." : "No tasks"}</p>
      ) : (<>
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
              <h2><span aria-hidden="true">●</span> {label(c)} <span>{sizes[ci]}</span></h2>
              {sizes[ci] ? cols[c].map((t, ri) => card(t, ci, ri)) : <p className="kempty muted">{data ? "No tasks" : "…"}</p>}
            </section>
          ))}
        </div>
      </div>
      </>)}
    </Pane>
  );
}

/// "a, b,,c " → ["a", "b", "c"]
export const splitLabels = (s: string) => s.split(",").map((l) => l.trim()).filter(Boolean);
