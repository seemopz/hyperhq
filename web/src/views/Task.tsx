import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { apiText, co, type Agent, type Comment, type Department, type DocSummary, type Goal, type InboxItem, type Member, type Project, type Run, type Task } from "../api";
import { activeProjects } from "./company/model";
import { label } from "../board";
import { toolLabel } from "../chat";
import { describe, type Line } from "../events";
import { useHotkeys } from "../hotkeys";
import { href, useRoute } from "../router";
import { usePoll } from "../poll";
import { Markdown } from "../markdown";
import { filePath, filesProblem, startTask, uploadFailure, uploadFiles } from "../files";
import { splitLabels, STATUSES } from "./Board";
import { Avatar, Button, Empty, ErrorLine, Key, Leader, Modal, Pane, Spinner, useAction, useDraft, usePhone, when } from "./common";
import { answerWith, DecisionCard, loadTaskDecisions, Options, Release, type Entry } from "./Inbox";
import { tokens } from "./Agents";
import "./Task.css";

interface TaskDetail {
  task: Task;
  comments: Comment[];
  depends_on: string[];
  children: string[];
  documents: DocSummary[];
  may_write: boolean;
  /// Comments the agent's running run took while it worked (steer).
  steered?: string[];
}

// Where the last hash change came from: esc on a task goes back to the inbox when it was opened there.
// Registered at import, so it runs before the router's listener renders the task.
let cameFrom = "";
if (typeof window !== "undefined") addEventListener("hashchange", (e) => { cameFrom = new URL(e.oldURL).hash; });

/// The page esc leads back to: the inbox when the task was opened from it, else the board.
export function backTo(from: string): { href: string; label: string } {
  return from.startsWith("#/inbox") ? { href: href({ view: "inbox" }), label: "inbox" } : { href: href({ view: "board" }), label: "board" };
}

/// One line of a thread (task comments, chat messages); events are system lines between the bubbles.
/// `steps`: what an agent did on its way to an answer (a chat), shown folded; open while it still `working`.
/// `note`: a muted line under the bubble (e.g. a comment that went into the running run).
export interface Msg {
  id: string; who: string; agent: boolean; me: boolean; ms: number; body: string; event?: boolean;
  steps?: { id: string; kind: "text" | "tool"; body: string }[]; working?: boolean; note?: string;
}

/// A message right after one of the same sender (within 5 min) drops its avatar and name line.
export const grouped = (msgs: Msg[]) =>
  msgs.map((m, i) => {
    const p = msgs[i - 1];
    const plain = (x: Msg) => !x.event && !x.steps;
    return { ...m, cont: plain(m) && !!p && plain(p) && p.who === m.who && m.ms - p.ms < 300_000 };
  });

/// An agent's steps: its texts between tool calls and its tool calls, one line each.
function Steps({ m }: { m: Msg }) {
  const steps = m.steps ?? [];
  const summary = `${m.who} ${m.working ? "is working" : "worked"} · ${steps.length} step${steps.length === 1 ? "" : "s"}`;
  return (
    <details className="tk-steps" open={m.working}>
      <summary><span className={m.working ? "sky" : undefined}>{summary}</span></summary>
      <ol>
        {steps.map((s) => s.kind === "tool" ? (
          <li key={s.id} className="tool"><span aria-hidden="true">▸</span><code>{toolLabel(s.body)}</code></li>
        ) : (
          <li key={s.id} className="text"><Markdown text={s.body} breaks /></li>
        ))}
      </ol>
    </details>
  );
}

/// Runs newest first with their number (#1 is the oldest; the API lists them oldest first).
export const numbered = (runs: Run[]) => runs.map((run, i) => ({ run, n: i + 1 })).reverse();

/// Whether a comment now goes straight into the assignee's running run (steer, spec §6.4): the
/// same rule as the worker's, which never hands a comment to a review, triage or answer-only run.
export const steersInto = (live: Run | undefined, assignee: string | null | undefined) =>
  !!live && !!assignee && live.agent_id === assignee
  && !["review", "triage", "mention", "agent_mention", "mention_retry"].includes(live.trigger);

const failed = (r: Run) => r.status === "finished" && r.outcome !== "success";
const runState = (r: Run) => (r.status === "finished" ? (r.outcome ?? "finished") : r.status).replace(/_/g, " ");
/// What a queued run waits for: its backoff, or, once due, whatever holds it (a run limit, a pause, a used-up budget).
export const queuedNote = (r: Run, now: number) =>
  r.status !== "queued" ? null
    : r.not_before_ms > now ? `retry at ${when(r.not_before_ms)}`
    : r.waiting_for_hosts?.length ? `waiting for host ${r.waiting_for_hosts.join(", ")}`
    : r.waiting_for_runner ? `waiting for runner ${r.waiting_for_runner}`
    : "waiting to start";
const runTone = (r: Run) => (r.status === "running" ? "sky" : failed(r) ? "warn" : "muted");
const PRIO: Record<string, [string, string]> = { urgent: ["!!", "warn"], high: ["!", "vio"], low: ["↓", "muted"] };
const TONE: Record<string, string> = { in_progress: "vio", in_review: "vio", blocked: "warn", done: "ok" };

const focusComposer = () => document.querySelector<HTMLTextAreaElement>("[data-composer]")?.focus();

/// The conversation: bubbles in Markdown (mine on the right), events as rules, the typing line with the spinner while an agent works.
/// Scrolls to the end only when new lines arrive and the reader was already at the end.
export function Thread({ msgs, typing, empty }: { msgs: Msg[]; typing?: string | null; empty?: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const last = useRef<{ n: number; h: number; doc: number } | null>(null);
  // Lines, so that a new step counts like a new message.
  const size = msgs.reduce((n, m) => n + 1 + (m.steps?.length ?? 0), 0);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const prev = last.current;
    last.current = { n: size, h: el.scrollHeight, doc: document.documentElement.scrollHeight };
    if (prev && size <= prev.n && !typing) return;
    if (el.scrollHeight > el.clientHeight + 1) {
      // Wide screens: the thread is its own scroller.
      if (!prev || prev.h - el.scrollTop - el.clientHeight < 60) el.scrollTop = el.scrollHeight;
    } else if (prev && prev.doc - scrollY - innerHeight < 80) {
      // Phones: the page scrolls; follow only a reader who is at its end.
      el.lastElementChild?.scrollIntoView({ block: "end" });
    }
  }, [size, typing]);
  return (
    <div className="tk-thread" ref={box} role="log" aria-label="Conversation">
      {msgs.length === 0 && empty}
      {grouped(msgs).map((m) => m.steps ? <Steps key={m.id} m={m} /> : m.event ? (
        <div key={m.id} className="ev"><span aria-hidden="true">▸</span><span className="pre">{m.body}</span><span>{when(m.ms)}</span></div>
      ) : (
        <div key={m.id} className={["msg", m.me && "me", m.cont && "cont"].filter(Boolean).join(" ")}>
          <Avatar name={m.who} agent={m.agent} size={28} />
          <div className="msg-body">
            <span className={m.cont ? "sr" : "muted"}><span className={m.me ? "vio" : undefined}>{m.who}</span> · {when(m.ms)}</span>
            <div className="bubble"><Markdown text={m.body} breaks /></div>
            {m.note && <span className="muted tk-sm">{m.note}</span>}
          </div>
        </div>
      ))}
      {typing && <div className="row sky typing"><Spinner /><span>{typing}</span></div>}
    </div>
  );
}

/// Message box: Enter sends on a keyboard (Shift+Enter new line), on touch screens Return stays a new line.
export function Composer(
  { value, onChange, send, onSent, placeholder, to, interrupt }:
  {
    value: string; onChange: (v: string) => void; send: (body: string) => Promise<unknown>; onSent?: () => unknown; placeholder: string; to?: string | null;
    /// The assignee is working: a comment goes into its running run, or, through this, stops that run first.
    interrupt?: (body: string) => Promise<unknown>;
  },
) {
  const act = useAction();
  const submit = (e?: FormEvent, how = send) => {
    e?.preventDefault();
    const body = value.trim();
    if (!body || act.busy) return;
    act.run(() => how(body), () => {
      onChange("");
      return onSent?.();
    });
  };
  return (
    <form className="tk-composer" onSubmit={submit}>
      {to && (interrupt
        ? <p className="sky">goes to the running run of <span className="vio">{to}</span> · Interrupt stops it and starts over with your comment</p>
        : <p className="muted">to <span className="vio">{to}</span> (assignee) · @name also wakes another agent</p>)}
      <label className="tk-input"><span className="vio" aria-hidden="true">›</span>
        <textarea data-composer rows={2} aria-label="Message" placeholder={placeholder} value={value} onChange={(e) => onChange(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing && !matchMedia("(pointer: coarse)").matches) submit(e);
          }} />
      </label>
      <ErrorLine error={act.error} />
      <div className="row wrap">
        <Button variant="primary" type="submit" disabled={act.busy || !value.trim()}><span className="kbd">[<Key k="enter" />] </span>send</Button>
        {interrupt && (
          <Button variant="danger" disabled={act.busy || !value.trim()} onClick={() => submit(undefined, interrupt)}
            title="Stop the running run; your comment then starts the next one">Interrupt</Button>
        )}
        <span className="muted kbd"><Key k="shift+enter" /> new line</span>
      </div>
    </form>
  );
}

/// Open on wide screens (summary hidden), folded behind one line on phones.
export function Fold({ summary, className, open, children }: { summary: string; className?: string; open?: boolean; children: ReactNode }) {
  const phone = usePhone();
  return (
    <details className="tk-fold" open={open || !phone}>
      <summary>{summary}</summary>
      <div className={className}>{children}</div>
    </details>
  );
}

export function TaskView({ id }: { id: string }) {
  const call = co;
  // `#/tasks/<id>/runs/<run>` (the dashboard's timeline): that run's protocol opens.
  const route = useRoute();
  const linked = route.view === "task" ? route.run : undefined;
  const [back] = useState(() => backTo(cameFrom));
  const { data, error, reload } = usePoll(
    async () => {
      const [detail, runs, agents, members, tasks, projects, goals, me, departments, inbox, decisions] = await Promise.all([
        call("GET", `/tasks/${id}`) as Promise<TaskDetail>,
        call("GET", `/tasks/${id}/runs`) as Promise<Run[]>,
        call("GET", "/agents") as Promise<Agent[]>,
        (call("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
        (call("GET", "/tasks") as Promise<Task[]>).catch(() => [] as Task[]),
        (call("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
        (call("GET", "/goals") as Promise<Goal[]>).catch(() => [] as Goal[]),
        (call("GET", "/me") as Promise<{ user_id: string }>).catch(() => null),
        call("GET", "/departments") as Promise<Department[]>,
        (call("GET", "/inbox") as Promise<InboxItem[]>).catch(() => [] as InboxItem[]),
        loadTaskDecisions(id, call).catch(() => [] as Entry[]),
      ]);
      const question = inbox.find((i) => i.kind === "question" && i.task_id === id);
      return { ...detail, runs, agents, members, tasks, projects, goals, departments, question, decisions, me: me?.user_id ?? null };
    },
    5_000,
    [id],
  );
  const act = useAction();
  const key = `${id}`;
  const [comment, setComment] = useDraft(`task-comment:${key}`);
  // While editing: the text when editing began (JSON), so Save sends only the fields changed here.
  const [edit, setEdit] = useDraft(`task-edit:${key}`);
  const [title, setTitle] = useDraft(`task-title:${key}`);
  const [desc, setDesc] = useDraft(`task-desc:${key}`);
  const endEdit = () => {
    setEdit("");
    setTitle("");
    setDesc("");
    requestAnimationFrame(() => document.querySelector<HTMLElement>("[data-edit]")?.focus());
  };
  const startEdit = () => {
    if (!data) return;
    setEdit(JSON.stringify({ title: data.task.title, description: data.task.description }));
    setTitle(data.task.title);
    setDesc(data.task.description);
  };
  useHotkeys([
    { key: "i", text: "write", status: true, run: focusComposer },
    { key: "e", text: "edit", status: true, run: () => (edit ? endEdit() : startEdit()) },
    { key: "esc", text: back.label, status: true, run: () => (location.hash = back.href) },
  ]);

  if (!data) {
    return error ? (
      <Pane title="task" h1 className="full">
        <Empty title={error} action={<a className="btn" href={back.href}>← {back.label}</a>} />
      </Pane>
    ) : null;
  }
  const { task, comments, runs, agents } = data;
  const names = new Map(agents.map((a) => [a.id, a.name]));
  const people = new Map(data.members.map((m) => [m.user_id, m.name]));
  const steered = new Set(data.steered ?? []);
  const update = (patch: Record<string, unknown>) => act.run(() => call("PATCH", `/tasks/${id}`, patch), reload);
  const msgs: Msg[] = comments.map((c) => {
    const me = c.author_kind === "human" && c.author_id === data.me;
    const who = c.author_kind === "agent" ? `@${names.get(c.author_id ?? "") ?? "agent"}` : me ? "you" : people.get(c.author_id ?? "") ?? "a person";
    const note = steered.has(c.id) ? "taken by the running run" : undefined;
    return { id: c.id, who, agent: c.author_kind === "agent", me, ms: c.created_ms, body: c.body, event: c.author_kind === "system", note };
  });
  const agent = agents.find((a) => a.id === task.assignee_agent_id);
  const assignee = agent ? `@${agent.name}` : task.assignee_user_id ? people.get(task.assignee_user_id) ?? "a person" : null;
  const live = runs.find((r) => r.status === "running");
  const closed = task.status === "done" || task.status === "cancelled";
  // A comment reopens a done task that has an agent; a cancelled one wakes nobody.
  const reopens = task.status === "done" && !!agent;
  const hint = task.status === "cancelled" ? "This task is cancelled: comments wake nobody. Reopen it to wake its agent."
    : reopens ? "A comment reopens this task and wakes its agent; @name asks that agent"
    : task.status === "done" ? "This task is done: only @name wakes an agent" : "Write a comment; @name wakes that agent";
  const liveName = live && `@${names.get(live.agent_id) ?? "agent"}`;
  const list = numbered(runs);
  const liveN = live && list.find((x) => x.run === live)?.n;
  const prio = PRIO[task.priority];
  const save = async (e: FormEvent) => {
    e.preventDefault();
    const base = JSON.parse(edit) as { title: string; description: string };
    const patch = Object.fromEntries(Object.entries({ title: title.trim(), description: desc }).filter(([k, v]) => v !== base[k as keyof typeof base]));
    if (Object.keys(patch).length === 0 || (await update(patch))) endEdit();
  };

  const head = (
    <header className="tk-head">
      <div className="row wrap tk-title">
        <h1>{task.title}</h1>
        <span className={`chip ${live ? "tk-live" : TONE[task.status] ?? ""}`}><span aria-hidden="true">●</span> {label(task.status)}</span>
        {prio && <span className={`chip ${prio[1]}`}>{prio[0]} {task.priority}</span>}
        <span className="muted">updated {when(task.updated_ms)}</span>
        <span className="row push">
          {!edit && <Button data-edit onClick={startEdit}>[e] Edit</Button>}
          <a className="back" href={back.href}><Key k="esc" /> ← {back.label}</a>
        </span>
      </div>
      {edit ? (
        <form className="stack" onSubmit={save}>
          <label>Title<input value={title} onChange={(e) => setTitle(e.target.value)} required autoFocus autoComplete="off" /></label>
          <label>Description<textarea className="prose" rows={4} value={desc} onChange={(e) => setDesc(e.target.value)} /></label>
          <div className="row">
            <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
            <Button onClick={endEdit}>Cancel</Button>
          </div>
        </form>
      ) : task.description ? <Clamp text={task.description} /> : <p className="prose dim tk-sm">No description yet.</p>}
      {task.triage && <p className="warn">In its department's inbox: give it an assignee.</p>}
      {task.held && (
        <div className="tk-approve" role="group" aria-label="Approval">
          <span className="warn">awaiting approval</span>
          <p>An agent made this task for {assignee ?? "a person"}. It reaches them when the lead of its department lets it through.</p>
          <div className="row wrap"><Release task={task.id} done={reload} /></div>
        </div>
      )}
      <ErrorLine error={error ?? act.error} />
    </header>
  );

  return (
    <>
      <Pane name="chat" title={`thread ${comments.length}`} className="flush grow chatpane taskpane">
        {head}
        <Thread msgs={msgs} typing={liveName && `${liveName} is working on it…`}
          empty={<p className="muted">No comments yet.{!closed && " Write one below; @name wakes that agent."}</p>} />
        {data.question?.choices && data.may_write && !closed && (
          <div className="tk-ask" role="group" aria-label="Open question">
            <Markdown text={data.question.message} breaks />
            <Options choices={data.question.choices} disabled={act.busy}
              pick={(label) => act.run(() => answerWith(call, id, label), reload)} />
            <p className="muted">Or answer in your own words below.</p>
          </div>
        )}
        {data.decisions.length > 0 && data.may_write && (
          <div className="tk-ask" role="group" aria-label="Waiting for a decision">
            {data.decisions.map((e) => <DecisionCard key={e.id} e={e} done={reload} />)}
          </div>
        )}
        <Composer value={comment} onChange={setComment} to={closed && !reopens ? null : agent && `@${agent.name}`}
          placeholder={hint}
          send={(body) => call("POST", `/tasks/${id}/comments`, { body })} onSent={reload}
          interrupt={!closed && steersInto(live, task.assignee_agent_id) ? (body) => call("POST", `/tasks/${id}/comments`, { body, interrupt: true }) : undefined} />
      </Pane>
      <div className="col side taskside" role="region" aria-label="Task details">
        <Pane name="details" title="details">
          <div className="row tk-who">
            <Avatar name={assignee ?? "?"} agent={!!agent} size={32} />
            <div>
              {assignee ?? "nobody"} <span className="muted">assignee</span><br />
              {live && live.agent_id === task.assignee_agent_id ? <span className="sky"><Spinner /> working on it</span>
                : agent?.paused ? <span className="warn">paused</span>
                : <span className="muted">{agent ? "no run right now" : assignee ? "person" : "not assigned"}</span>}
            </div>
          </div>
          <Fold summary="assignee, status, due, project, labels" className="stack gap6">
            <Leader label="assignee">
              <select aria-label="Assignee"
                value={task.assignee_agent_id ? `a:${task.assignee_agent_id}` : task.assignee_user_id ? `u:${task.assignee_user_id}` : ""}
                onChange={(e) => {
                  const v = e.target.value;
                  if (v === "") update({ assignee_agent_id: "" });
                  if (v.startsWith("a:")) update({ assignee_agent_id: v.slice(2) });
                  if (v.startsWith("u:")) update({ assignee_user_id: v.slice(2) });
                }}>
                <option value="">nobody</option>
                <optgroup label="Agents">{agents.map((a) => <option key={a.id} value={`a:${a.id}`}>{a.name}</option>)}</optgroup>
                <optgroup label="People">{data.members.map((m) => <option key={m.user_id} value={`u:${m.user_id}`}>{m.name}</option>)}</optgroup>
              </select>
            </Leader>
            <Leader label="status">
              <select aria-label="Status" value={task.status} onChange={(e) => update({ status: e.target.value })}>
                {STATUSES.map((s) => <option key={s} value={s}>{label(s)}</option>)}
              </select>
            </Leader>
            <Leader label="priority">
              <select aria-label="Priority" value={task.priority} onChange={(e) => update({ priority: e.target.value })}>
                {["low", "normal", "high", "urgent"].map((p) => <option key={p}>{p}</option>)}
              </select>
            </Leader>
            <Leader label="due"><Due ms={task.due_ms} save={(due_ms) => update({ due_ms })} /></Leader>
            <Leader label="department">
              <select aria-label="Department: choosing another hands the task over to its inbox" value={task.department_id}
                title="Choosing another department hands the task over: it loses its assignee and waits in that department's inbox."
                onChange={(e) => act.run(() => call("POST", `/tasks/${id}/handover`, { department_id: e.target.value }), reload)}>
                {data.departments.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
              </select>
            </Leader>
            <Leader label="project">
              <select aria-label="Project" value={task.project_id ?? ""} onChange={(e) => update({ project_id: e.target.value })}>
                <option value="">none</option>
                {activeProjects(data.projects, task.project_id).map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
              </select>
            </Leader>
            <Leader label="goal">
              <select aria-label="Goal" value={task.goal_id ?? ""} onChange={(e) => update({ goal_id: e.target.value })}>
                <option value="">none</option>
                {data.goals.filter((g) => g.status === "active" || g.id === task.goal_id).map((g) => <option key={g.id} value={g.id}>{g.title}</option>)}
              </select>
            </Leader>
            <Labels labels={task.labels} busy={act.busy} save={(labels) => update({ labels })} />
          </Fold>
        </Pane>
        <Links task={task} dependsOn={data.depends_on} subtasks={data.children} docs={data.documents} tasks={data.tasks} done={reload}
          add={data.may_write && !closed && <AddSubtask parent={task.id} agents={agents} members={data.members} tasks={data.tasks} done={reload} />} />
        <TaskFiles key={id} id={id} mayWrite={data.may_write} />
        <Results id={id} />
        <Pane name="runs" title={<>runs {runs.length}{live && <> · <Spinner className="sky" /> #{liveN} live</>}</>}>
          {runs.length === 0 ? <Empty title="No runs yet." hint="Runs start when an agent works on the task." /> : (
            <Fold summary={`${runs.length} runs${live ? ` · #${liveN} live` : ""}`} className="tk-rows" open={!!linked}>
              {list.map(({ run, n }) => <RunItem key={run.id} run={run} n={n} agent={names.get(run.agent_id)} done={reload} linked={run.id === linked} />)}
            </Fold>
          )}
        </Pane>
      </div>
    </>
  );
}

/// The description clamped to two lines; "more" shows only when the clamp cuts something.
// shortcut: measured when the text changes, not on resize.
function Clamp({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  const [cut, setCut] = useState(false);
  const p = useRef<HTMLParagraphElement>(null);
  useLayoutEffect(() => {
    if (p.current && !open) setCut(p.current.scrollHeight > p.current.clientHeight + 1);
  }, [text, open]);
  return (
    <div className="stack gap2">
      <p ref={p} id="tk-desc" className={open ? "prose dim tk-sm pre" : "prose dim tk-sm pre tk-clamp"}>{text}</p>
      {(cut || open) && (
        <button type="button" className="tk-link vio" aria-expanded={open} aria-controls="tk-desc" onClick={() => setOpen(!open)}>{open ? "▾ less" : "▸ more"}</button>
      )}
    </div>
  );
}

/// Labels as chips; editing turns them into one comma-separated field.
function Labels({ labels, busy, save }: { labels: string[]; busy: boolean; save: (labels: string[]) => Promise<boolean> }) {
  const [text, setText] = useState<string | null>(null);
  if (text === null) {
    return (
      <div className="row wrap">
        <span className="muted">labels</span>
        <span className="row wrap gap6 fill">{labels.map((l) => <span key={l} className="chip">#{l}</span>)}</span>
        <Button size="sm" onClick={() => setText(labels.join(", "))}>{labels.length ? "Edit labels" : "Add labels"}</Button>
      </div>
    );
  }
  return (
    <form className="row wrap" onSubmit={async (e) => { e.preventDefault(); if (await save(splitLabels(text))) setText(null); }}>
      <input className="fill" aria-label="Labels" value={text} onChange={(e) => setText(e.target.value)} placeholder="comma separated" autoFocus autoComplete="off" />
      <Button variant="primary" size="sm" type="submit" disabled={busy}>Save</Button>
      <Button size="sm" onClick={() => setText(null)}>Cancel</Button>
    </form>
  );
}

/// Saved when the field loses focus: saving on every change would send half-typed dates.
function Due({ ms, save }: { ms: number | null; save: (ms: number) => Promise<boolean> }) {
  const [draft, setDraft] = useState<string | null>(null);
  const commit = async () => {
    if (draft === null) return;
    if (draft === localInput(ms) || (await save(draft ? new Date(draft).getTime() : 0))) setDraft(null);
  };
  return (
    <input type="datetime-local" aria-label="Due" value={draft ?? localInput(ms)} onChange={(e) => setDraft(e.target.value)}
      onBlur={(e) => (e.currentTarget.validity.badInput ? setDraft(null) : commit())} />
  );
}

/// A time as the value of a `datetime-local` input (local time, minutes).
function localInput(ms: number | null): string {
  if (!ms) return "";
  const d = new Date(ms);
  return new Date(d.getTime() - d.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

/// Parent, sub-tasks, what the task waits for and its documents, each editable in place.
function Links(
  { task, dependsOn, subtasks, docs, tasks, done, add }:
  { task: Task; dependsOn: string[]; subtasks: string[]; docs: DocSummary[]; tasks: Task[]; done: () => void; add?: ReactNode },
) {
  const call = co;
  const act = useAction();
  const [dep, setDep] = useState("");
  const [all, setAll] = useState<DocSummary[] | null>(null);
  const [doc, setDoc] = useState("");
  const title = (t: string) => tasks.find((x) => x.id === t)?.title ?? t.slice(-6);
  const link = (t: string) => <a className="vio fill" href={href({ view: "task", id: t })}>{title(t)}</a>;
  const candidates = tasks.filter((t) => t.id !== task.id && !dependsOn.includes(t.id) && !["done", "cancelled"].includes(t.status));
  const attached = new Set(docs.map((d) => d.id));
  return (
    <Pane name="links" title="links">
      <Fold summary={`${dependsOn.length} waits · ${docs.length} documents`} className="stack">
        {task.parent_task_id && <div className="row"><span className="muted">part of</span>{link(task.parent_task_id)}</div>}
        {(subtasks.length > 0 || add) && (
          <div className="stack gap2"><span className="muted">sub-tasks</span>{subtasks.map((c) => <div key={c} className="row">{link(c)}</div>)}{add}</div>
        )}
        <div className="stack gap4">
          <h3 className="muted">waits for</h3>
          {dependsOn.map((d) => (
            <div key={d} className="row">{link(d)}
              <Button variant="danger" size="sm" aria-label={`Stop waiting for ${title(d)}`} disabled={act.busy}
                onClick={() => act.run(() => call("DELETE", `/tasks/${task.id}/dependencies/${d}`), done)}>Remove</Button>
            </div>
          ))}
          <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("POST", `/tasks/${task.id}/dependencies`, { depends_on: dep }), () => { setDep(""); done(); }); }}>
            <select className="fill" aria-label="Wait for" value={dep} onChange={(e) => setDep(e.target.value)}>
              <option value="">{dependsOn.length ? "and another task…" : "nothing yet; pick a task…"}</option>
              {candidates.map((t) => <option key={t.id} value={t.id}>{t.title}</option>)}
            </select>
            <Button type="submit" disabled={act.busy || !dep}>Add</Button>
          </form>
        </div>
        <div className="stack gap4">
          <div className="row"><h3 className="muted fill">documents</h3>
            {all === null && <Button size="sm" onClick={() => act.run(async () => setAll(await call("GET", "/documents")))}>Attach</Button>}
          </div>
          {docs.map((d) => (
            <div key={d.id} className="row"><a className="vio fill" href={href({ view: "doc", id: d.id })}>{d.title}</a>
              <Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/tasks/${task.id}/documents/${d.id}`), done)}>Detach</Button>
            </div>
          ))}
          {docs.length === 0 && all === null && <p className="muted">No documents attached.</p>}
          {all !== null && (
            <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("POST", `/tasks/${task.id}/documents`, { document_id: doc }), () => { setDoc(""); setAll(null); done(); }); }}>
              <select className="fill" aria-label="Document" value={doc} onChange={(e) => setDoc(e.target.value)} required autoFocus>
                <option value="">choose…</option>
                {all.filter((d) => !attached.has(d.id)).map((d) => <option key={d.id} value={d.id}>{d.title}</option>)}
              </select>
              <Button variant="primary" type="submit" disabled={act.busy || !doc}>Attach</Button>
              <Button onClick={() => setAll(null)}>Cancel</Button>
            </form>
          )}
        </div>
        <ErrorLine error={act.error} />
      </Fold>
    </Pane>
  );
}

/// The `POST /tasks` body of a sub-task ("a:<id>" assignee is an agent, "u:<id>" a person);
/// the server gives it the parent's project, goal and department.
export function subtaskBody(parent: string, title: string, assignee: string, dependsOn: string[]) {
  const id = assignee.slice(2);
  return {
    title: title.trim(),
    parent_task_id: parent,
    assignee_agent_id: assignee.startsWith("a:") ? id : undefined,
    assignee_user_id: assignee.startsWith("u:") ? id : undefined,
    depends_on: dependsOn,
  };
}

/// Adds a sub-task by hand: title, assignee and, folded, the open tasks it waits for.
export function AddSubtask(
  { parent, agents, members, tasks, done }: { parent: string; agents: Agent[]; members: Member[]; tasks: Task[]; done: () => void },
) {
  const act = useAction();
  const [title, setTitle] = useState("");
  const [assignee, setAssignee] = useState("");
  const [deps, setDeps] = useState<string[]>([]);
  const open = tasks.filter((t) => t.id !== parent && !["done", "cancelled"].includes(t.status));
  const submit = (e: FormEvent) => {
    e.preventDefault();
    act.run(() => co("POST", "/tasks", subtaskBody(parent, title, assignee, deps)), () => {
      setTitle("");
      setDeps([]);
      done();
    });
  };
  return (
    <form className="stack gap4" aria-label="New sub-task" onSubmit={submit}>
      <div className="row wrap">
        <input className="fill" aria-label="Sub-task title" placeholder="add a sub-task…" value={title} onChange={(e) => setTitle(e.target.value)} autoComplete="off" />
        <select aria-label="Sub-task assignee" value={assignee} onChange={(e) => setAssignee(e.target.value)}>
          <option value="">nobody</option>
          <optgroup label="Agents">{agents.map((a) => <option key={a.id} value={`a:${a.id}`}>{a.name}</option>)}</optgroup>
          <optgroup label="People">{members.map((m) => <option key={m.user_id} value={`u:${m.user_id}`}>{m.name}</option>)}</optgroup>
        </select>
        <Button type="submit" disabled={act.busy || !title.trim()}>Add</Button>
      </div>
      {open.length > 0 && (
        <details>
          <summary className="muted">waits for{deps.length ? ` ${deps.length}` : ""}…</summary>
          <select multiple size={Math.min(open.length, 5)} aria-label="Sub-task waits for" value={deps}
            onChange={(e) => setDeps(Array.from(e.target.selectedOptions, (o) => o.value))}>
            {open.map((t) => <option key={t.id} value={t.id}>{t.title}</option>)}
          </select>
        </details>
      )}
      <ErrorLine error={act.error} />
    </form>
  );
}

interface ResultFile {
  path: string;
  bytes: number;
  modified_ms: number;
}

function size(bytes: number): string {
  return bytes < 1024 ? `${bytes} B` : bytes < 1 << 20 ? `${(bytes / 1024).toFixed(1)} KB` : `${(bytes / (1 << 20)).toFixed(1)} MB`;
}

/// Rows of files below `base`: text, Markdown and images open inline, others open in a new tab.
function FileRows({ base, files, remove }: { base: string; files: ResultFile[]; remove?: (path: string) => void }) {
  const [open, setOpen] = useState<string | null>(null);
  const [text, setText] = useState<string | null>(null);
  const shown = useRef<string | null>(null);
  const url = (p: string) => `${base}/${filePath(p)}`;
  const kind = (p: string) => (/\.(png|jpe?g|gif|webp)$/i.test(p) ? "image" : /\.(md|markdown|txt|log|csv|json|ya?ml|toml|diff|patch)$/i.test(p) ? "text" : "file");
  const show = async (p: string) => {
    shown.current = open === p ? null : p;
    if (open === p) return setOpen(null);
    setOpen(p);
    setText(null);
    if (kind(p) !== "text") return;
    const body = await apiText(url(p)).catch((e) => `Could not load: ${e instanceof Error ? e.message : e}.`);
    // Another file may have been opened meanwhile; its text must not be replaced by this one.
    if (shown.current === p) setText(body);
  };
  return (
    <Fold summary={`${files.length} files`} className="tk-rows">
      {files.map((f) => {
        const k = kind(f.path);
        const meta = <><br /><span className="muted">{size(f.bytes)} · {when(f.modified_ms)}</span></>;
        return (
          <div key={f.path} className="stack gap6 tk-line">
            <div className="row">
              {k === "file" ? (
                <a className="tk-link fill" href={url(f.path)} target="_blank" rel="noopener"><span className="vio">{f.path}</span> <span className="muted" aria-hidden="true">↗</span>{meta}</a>
              ) : (
                <button type="button" className="tk-link fill" aria-expanded={open === f.path} onClick={() => show(f.path)}>
                  <span className="muted" aria-hidden="true">{open === f.path ? "▾" : "▸"}</span> <span className="vio">{f.path}</span>{meta}
                </button>
              )}
              <a className="btn sm" href={url(f.path)} download aria-label={`Download ${f.path}`} title="Download"><span aria-hidden="true">↓</span></a>
              {remove && <Button size="sm" aria-label={`Remove ${f.path}`} title="Remove" onClick={() => remove(f.path)}><span aria-hidden="true">×</span></Button>}
            </div>
            {open === f.path && k === "image" && <img src={url(f.path)} alt={f.path} className="preview" />}
            {open === f.path && k === "text" && (text === null ? <p className="muted">Loading…</p>
              : /\.(md|markdown)$/i.test(f.path) ? <div className="tk-preview"><Markdown text={text} /></div>
              : <pre className="code">{text}</pre>)}
          </div>
        );
      })}
    </Fold>
  );
}

/// Files people attached: every run of the task gets a copy.
function TaskFiles({ id, mayWrite }: { id: string; mayWrite: boolean }) {
  const path = `/tasks/${encodeURIComponent(id)}/files`;
  const { data, reload } = usePoll(() => co("GET", path) as Promise<ResultFile[]>, 15_000, [id]);
  const [removing, setRemoving] = useState<string | null>(null);
  const act = useAction();
  if (!data || (data.length === 0 && !mayWrite)) return null;
  const add = (picked: File[]) =>
    act.run(async () => {
      const problem = filesProblem(picked);
      if (problem) throw new Error(problem);
      // Files before a failed one are there already: the list shows them either way.
      await uploadFiles(id, picked).finally(reload);
    });
  return (
    <Pane name="files" title={data.length ? `files ${data.length}` : "files"}>
      {data.length > 0 && <FileRows base={`/api/company${path}`} files={data} remove={mayWrite ? setRemoving : undefined} />}
      {mayWrite && (
        <input type="file" multiple aria-label="Add files" disabled={act.busy}
          onChange={(e) => { const picked = [...(e.target.files ?? [])]; e.target.value = ""; if (picked.length) add(picked); }} />
      )}
      {mayWrite && data.length === 0 && <p className="hint">Every run of the task gets a copy of the files here.</p>}
      <ErrorLine error={act.error ?? uploadFailure.get(id) ?? null} />
      {mayWrite && uploadFailure.has(id) && (
        <div><Button size="sm" disabled={act.busy} onClick={() => act.run(() => startTask(id), reload)}>Start the agent</Button></div>
      )}
      {removing && (
        <Modal title="remove file" onClose={() => setRemoving(null)} narrow>
          <p>Remove {removing}? It cannot be brought back.</p>
          <div className="row wrap">
            <Button variant="danger" disabled={act.busy}
              onClick={() => { act.run(() => co("DELETE", `${path}/${filePath(removing)}`), reload); setRemoving(null); }}>Remove</Button>
            <Button onClick={() => setRemoving(null)} autoFocus>Cancel</Button>
          </div>
        </Modal>
      )}
    </Pane>
  );
}

/// Files the agent put into `results/` (spec §12).
function Results({ id }: { id: string }) {
  const { data } = usePoll(() => co("GET", `/tasks/${id}/artifacts`) as Promise<ResultFile[]>, 15_000, [id]);
  if (!data || data.length === 0) return null;
  return (
    <Pane name="results" title={`results ${data.length}`}>
      <FileRows key={id} base={`/api/company/tasks/${encodeURIComponent(id)}/artifacts`} files={data} />
    </Pane>
  );
}

/// One line per run (glyph, #n, state, trigger, time); details, Stop and the protocol open under it.
function RunItem({ run, n, agent, done, linked }: { run: Run; n: number; agent?: string; done: () => void; linked?: boolean }) {
  const running = run.status === "running";
  const [open, setOpen] = useState(running || !!linked);
  const ref = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    if (linked) ref.current?.scrollIntoView({ block: "start" });
  }, [linked]);
  const act = useAction();
  const glyph = running ? <Spinner /> : <span aria-hidden="true">{run.status === "queued" ? "·" : failed(run) ? "■" : "✓"}</span>;
  return (
    <details ref={ref} className="tk-run" open={open} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary className="row">
        <span className={`tk-glyph ${runTone(run)}`}>{glyph}</span>
        <span>#{n}</span>
        <span className={`tk-state ${runTone(run)}`}>{runState(run)}</span>
        <span className="muted fill">{run.trigger}</span>
        <span className="muted tk-when">{queuedNote(run, Date.now()) ?? when(run.started_ms ?? run.created_ms)}</span>
      </summary>
      {open && (
        <div className="stack gap6 tk-runbody">
          <p className="muted">@{agent ?? "agent"}{run.attempt > 1 ? ` · attempt ${run.attempt}` : ""}{run.tokens !== null ? ` · ${tokens(run.tokens)} tokens` : ""}{run.cost_usd !== null ? ` · $${run.cost_usd.toFixed(2)} API equivalent` : ""}</p>
          {run.outcome_detail && <p className="muted pre">{run.outcome_detail.slice(0, 500)}</p>}
          {running && <div><Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => co("POST", `/runs/${run.id}/stop`), done)}>Stop</Button></div>}
          <ErrorLine error={act.error} />
          {run.status !== "queued" && <Protocol run={run} />}
        </div>
      )}
    </details>
  );
}

const MARK: Record<Line["kind"], [string, string]> = { tool: ["▸", "muted"], result: ["✓", "ok"], error: ["!", "danger"], info: [" ", "muted"], text: [" ", ""] };

/// The run's stream, polled every second while it runs (spec §15: live view). Polling on purpose:
/// the CLI emits whole messages seconds apart, so SSE would save under a second (TODO.md, Ideas).
function Protocol({ run }: { run: Run }) {
  const [lines, setLines] = useState<Line[]>([]);
  const after = useRef(-1);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    let alive = true;
    let loading = false;
    after.current = -1;
    setLines([]);
    const load = async () => {
      // A slow answer must not overlap the next tick: both would append the same events.
      if (loading) return;
      loading = true;
      try {
        const evs: { seq: number; event: string }[] = await co("GET", `/runs/${run.id}/events?after=${after.current}&limit=500`);
        if (!alive || evs.length === 0) return;
        after.current = evs[evs.length - 1].seq;
        setLines((l) => [...l, ...evs.flatMap((e) => describe(e.event))]);
      } finally {
        loading = false;
      }
    };
    load();
    const t = run.status === "running" ? setInterval(() => !document.hidden && load(), 1000) : undefined;
    return () => {
      alive = false;
      if (t) clearInterval(t);
    };
  }, [run.id, run.status]);
  const h = useRef(0);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    // Follow the end only when the reader is there.
    if (h.current - el.scrollTop - el.clientHeight < 40) el.scrollTop = el.scrollHeight;
    h.current = el.scrollHeight;
  }, [lines]);
  return (
    <div className="tk-log code" ref={box} role="log" aria-label={`Protocol of run ${run.id}`}>
      {lines.length === 0 && <span className="muted">{run.status === "finished" ? "No protocol (older protocols are removed after a while)." : "No output yet."}</span>}
      {lines.map((l, i) => <div key={i} className={MARK[l.kind][1]}><span aria-hidden="true">{MARK[l.kind][0]}</span><span className="pre">{l.text}</span></div>)}
      {run.status === "running" && <div className="sky"><Spinner /><span>working…</span></div>}
    </div>
  );
}
