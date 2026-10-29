import { useEffect, useRef, useState } from "react";
import { apiText, co, type Agent, type Comment, type DocSummary, type Goal, type Project, type Run, type Task } from "../api";
import { label } from "../board";
import { describe, type Line } from "../events";
import { href } from "../router";
import { usePoll } from "../poll";
import { splitLabels, STATUSES } from "./Board";
import { Avatar, Badge, ErrorLine, useAction, when } from "./common";
import { Release } from "./Inbox";
import { Markdown } from "../markdown";

interface TaskDetail {
  task: Task;
  comments: Comment[];
  depends_on: string[];
  children: string[];
  documents: DocSummary[];
}

export function TaskView({ slug, id }: { slug: string; id: string }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(
    async () => {
      const [detail, runs, agents, members, tasks, projects, goals] = await Promise.all([
        call("GET", `/tasks/${id}`) as Promise<TaskDetail>,
        call("GET", `/tasks/${id}/runs`) as Promise<Run[]>,
        call("GET", "/agents") as Promise<Agent[]>,
        (call("GET", "/members") as Promise<{ user_id: string; name: string }[]>).catch(() => []),
        (call("GET", "/tasks") as Promise<Task[]>).catch(() => []),
        (call("GET", "/projects") as Promise<Project[]>).catch(() => []),
        (call("GET", "/goals") as Promise<Goal[]>).catch(() => []),
      ]);
      return { ...detail, runs, agents, members, tasks, projects, goals };
    },
    5_000,
    [slug, id],
  );
  const act = useAction();
  if (!data) return <ErrorLine error={error} />;
  const { task, comments, runs, agents } = data;
  const names = new Map(agents.map((a) => [a.id, a.name]));
  const people = new Map(data.members.map((m) => [m.user_id, m.name]));
  const update = (patch: Record<string, unknown>) => act.run(() => call("PATCH", `/tasks/${id}`, patch), reload);
  const author = (c: Comment) =>
    c.author_kind === "agent"
      ? `@${names.get(c.author_id ?? "") ?? "agent"}`
      : c.author_kind === "human"
        ? people.get(c.author_id ?? "") ?? "a person"
        : "system";
  return (
    <section>
      <p><a className="back" href={href({ view: "board", slug })}>← Board</a></p>
      <EditableText task={task} save={(patch) => update(patch)} busy={act.busy} />
      <div className="detail">
      <div className="detail-main">
      <ErrorLine error={error ?? act.error} />
      <Related slug={slug} task={task} dependsOn={data.depends_on} children={data.children} tasks={data.tasks} done={reload} />
      <Attached slug={slug} id={id} docs={data.documents} done={reload} />
      <Results slug={slug} id={id} />
      <h3>Thread</h3>
      <ol className="thread">
        {comments.map((c) => (
          <li key={c.id} className={`comment a-${c.author_kind}`}>
            <Avatar name={author(c)} agent={c.author_kind === "agent"} size={28} />
            <div className="bubble">
              <div className="muted small"><span className="author">{author(c)}</span> · {when(c.created_ms)}</div>
              <div className="pre">{c.body}</div>
            </div>
          </li>
        ))}
      </ol>
      <CommentBox slug={slug} id={id} done={reload} />
      <h3>Runs</h3>
      {runs.length === 0 && <p className="muted">No runs yet.</p>}
      <ol className="runs">
        {[...runs].reverse().map((r) => <RunItem key={r.id} slug={slug} run={r} agent={names.get(r.agent_id)} done={reload} />)}
      </ol>
      </div>
      <aside className="props card" aria-label="Properties">
        <label>Status
          <select value={task.status} onChange={(e) => update({ status: e.target.value })}>
            {STATUSES.map((s) => <option key={s} value={s}>{label(s)}</option>)}
          </select>
        </label>
        <label>Assignee
          <select
            value={task.assignee_agent_id ? `a:${task.assignee_agent_id}` : task.assignee_user_id ? `u:${task.assignee_user_id}` : ""}
            onChange={(e) => {
              const v = e.target.value;
              if (v === "") update({ assignee_agent_id: "" });
              if (v.startsWith("a:")) update({ assignee_agent_id: v.slice(2) });
              if (v.startsWith("u:")) update({ assignee_user_id: v.slice(2) });
            }}
          >
            <option value="">nobody</option>
            <optgroup label="Agents">{agents.map((a) => <option key={a.id} value={`a:${a.id}`}>{a.name}</option>)}</optgroup>
            <optgroup label="People">{data.members.map((m) => <option key={m.user_id} value={`u:${m.user_id}`}>{m.name}</option>)}</optgroup>
          </select>
        </label>
        {task.held && <><span className="badge">awaiting approval</span><Release slug={slug} task={task.id} done={reload} /></>}
        <label>Priority
          <select value={task.priority} onChange={(e) => update({ priority: e.target.value })}>
            {["low", "normal", "high", "urgent"].map((p) => <option key={p}>{p}</option>)}
          </select>
        </label>
        <Due ms={task.due_ms} save={(due_ms) => update({ due_ms })} />
        <label>Project
          <select value={task.project_id ?? ""} onChange={(e) => update({ project_id: e.target.value })}>
            <option value="">none</option>
            {data.projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        </label>
        <label>Goal
          <select value={task.goal_id ?? ""} onChange={(e) => update({ goal_id: e.target.value })}>
            <option value="">none</option>
            {data.goals.filter((g) => g.status === "active" || g.id === task.goal_id).map((g) => <option key={g.id} value={g.id}>{g.title}</option>)}
          </select>
        </label>
        <div className="field"><span>Labels</span><Labels labels={task.labels} save={(labels) => update({ labels })} busy={act.busy} /></div>
      </aside>
      </div>
    </section>
  );
}

/// Parent, sub-tasks and what this task waits for; dependencies can be added and removed here.
function Related(
  { slug, task, dependsOn, children, tasks, done }:
  { slug: string; task: Task; dependsOn: string[]; children: string[]; tasks: Task[]; done: () => void },
) {
  const [pick, setPick] = useState("");
  const act = useAction();
  const call = co(slug);
  const title = (id: string) => tasks.find((t) => t.id === id)?.title ?? id.slice(-6);
  const link = (id: string) => <a href={href({ view: "task", slug, id })}>{title(id)}</a>;
  const candidates = tasks.filter((t) => t.id !== task.id && !dependsOn.includes(t.id) && !["done", "cancelled"].includes(t.status));
  return (
    <div className="small">
      {task.parent_task_id && <p>Part of {link(task.parent_task_id)}</p>}
      {children.length > 0 && <p>Sub-tasks: {children.map((d, i) => <span key={d}>{i > 0 && ", "}{link(d)}</span>)}</p>}
      <p>
        Waits for:{" "}
        {dependsOn.length === 0 && <span className="muted">nothing</span>}
        {dependsOn.map((d) => (
          <span key={d}>
            {link(d)}{" "}
            <button className="link" aria-label={`Stop waiting for ${title(d)}`} disabled={act.busy}
              onClick={() => act.run(() => call("DELETE", `/tasks/${task.id}/dependencies/${d}`), done)}>×</button>{" "}
          </span>
        ))}
      </p>
      <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("POST", `/tasks/${task.id}/dependencies`, { depends_on: pick }), () => { setPick(""); done(); }); }}>
        <label className="sr-only" htmlFor="dep">Wait for</label>
        <select id="dep" value={pick} onChange={(e) => setPick(e.target.value)}>
          <option value="">wait for another task…</option>
          {candidates.map((t) => <option key={t.id} value={t.id}>{t.title}</option>)}
        </select>
        <button type="submit" disabled={act.busy || !pick}>Add</button>
      </form>
      <ErrorLine error={act.error} />
    </div>
  );
}

/// Labels as badges; editing turns them into one comma-separated field.
function Labels({ labels, save, busy }: { labels: string[]; save: (labels: string[]) => Promise<boolean>; busy: boolean }) {
  const [text, setText] = useState<string | null>(null);
  if (text === null) {
    return (
      <span className="row wrap">
        {labels.map((l) => <span key={l} className="badge label">{l}</span>)}
        <button type="button" className="link" onClick={() => setText(labels.join(", "))}>{labels.length ? "edit labels" : "add labels"}</button>
      </span>
    );
  }
  return (
    <form className="row" onSubmit={async (e) => { e.preventDefault(); if (await save(splitLabels(text))) setText(null); }}>
      <input aria-label="Labels" value={text} onChange={(e) => setText(e.target.value)} placeholder="comma separated" autoFocus />
      <button type="submit" disabled={busy}>Save</button>
      <button type="button" className="link" onClick={() => setText(null)}>Cancel</button>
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
    <label>Due
      <input type="datetime-local" value={draft ?? localInput(ms)} onChange={(e) => setDraft(e.target.value)}
        onBlur={(e) => (e.currentTarget.validity.badInput ? setDraft(null) : commit())} />
    </label>
  );
}

/// A time as the value of a `datetime-local` input (local time, minutes).
function localInput(ms: number | null): string {
  if (!ms) return "";
  const d = new Date(ms);
  return new Date(d.getTime() - d.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

/// Title and description, shown as text until someone edits them.
function EditableText({ task, save, busy }: { task: Task; save: (patch: Record<string, unknown>) => Promise<boolean>; busy: boolean }) {
  const [edit, setEdit] = useState<{ title: string; description: string } | null>(null);
  // The text when editing began: compared against it, not the polled task, so someone else's
  // change meanwhile to the field not touched here survives.
  const [base, setBase] = useState({ title: "", description: "" });
  const start = () => {
    const b = { title: task.title, description: task.description };
    setBase(b);
    setEdit(b);
  };
  if (!edit) {
    return (
      <>
        <div className="row">
          <h2>{task.title}</h2>
          <span className="spacer" />
          <button className="link" onClick={start}>Edit</button>
        </div>
        {task.description && <p className="pre">{task.description}</p>}
      </>
    );
  }
  return (
    <form className="form" onSubmit={async (e) => {
      e.preventDefault();
      const patch = Object.fromEntries(Object.entries(edit).filter(([k, v]) => v !== base[k as keyof typeof base]));
      if (Object.keys(patch).length === 0 || (await save(patch))) setEdit(null);
    }}>
      <label>Title <input value={edit.title} onChange={(e) => setEdit({ ...edit, title: e.target.value })} required /></label>
      <label>Description <textarea rows={6} value={edit.description} onChange={(e) => setEdit({ ...edit, description: e.target.value })} /></label>
      <div className="row">
        <button type="submit" disabled={busy}>Save</button>
        <button type="button" className="link" onClick={() => setEdit(null)}>Cancel</button>
      </div>
    </form>
  );
}

/// Documents attached to the task, and attaching another one.
function Attached({ slug, id, docs, done }: { slug: string; id: string; docs: DocSummary[]; done: () => void }) {
  const [all, setAll] = useState<DocSummary[] | null>(null);
  const [pick, setPick] = useState("");
  const act = useAction();
  const call = co(slug);
  const attach = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(() => call("POST", `/tasks/${id}/documents`, { document_id: pick }), () => {
      setPick("");
      done();
    });
  };
  const attachedIds = new Set(docs.map((d) => d.id));
  return (
    <div className="small">
      <h3>Documents</h3>
      {docs.length === 0 && <p className="muted">None attached.</p>}
      <ul className="list">
        {docs.map((d) => (
          <li key={d.id}>
            <a href={href({ view: "doc", slug, id: d.id })}>{d.title}</a>{" "}
            <button className="link" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/tasks/${id}/documents/${d.id}`), done)}>
              Detach
            </button>
          </li>
        ))}
      </ul>
      {all === null ? (
        <button className="link" onClick={() => act.run(async () => setAll(await call("GET", "/documents")))}>Attach a document…</button>
      ) : (
        <form onSubmit={attach} className="row wrap">
          <label className="sr-only" htmlFor="attach-doc">Document</label>
          <select id="attach-doc" value={pick} onChange={(e) => setPick(e.target.value)} required>
            <option value="">choose…</option>
            {all.filter((d) => !attachedIds.has(d.id)).map((d) => <option key={d.id} value={d.id}>{d.title}</option>)}
          </select>
          <button type="submit" disabled={act.busy || !pick}>Attach</button>
        </form>
      )}
      <ErrorLine error={act.error} />
    </div>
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

/// Files the agent put into `results/` (spec §12): previews for text, images and PDF, else download.
function Results({ slug, id }: { slug: string; id: string }) {
  const { data, error } = usePoll(() => co(slug)("GET", `/tasks/${id}/artifacts`) as Promise<ResultFile[]>, 15_000, [slug, id]);
  const [open, setOpen] = useState<string | null>(null);
  const [text, setText] = useState<string | null>(null);
  const shown = useRef<string | null>(null);
  const url = (p: string) =>
    `/api/companies/${encodeURIComponent(slug)}/tasks/${encodeURIComponent(id)}/artifacts/${p.split("/").map(encodeURIComponent).join("/")}`;
  const kind = (p: string) => {
    const ext = p.split(".").pop()?.toLowerCase() ?? "";
    if (["png", "jpg", "jpeg", "gif", "webp"].includes(ext)) return "image";
    if (ext === "pdf") return "pdf";
    if (["md", "markdown", "txt", "log", "csv", "json", "yaml", "yml", "toml", "diff", "patch"].includes(ext)) return "text";
    return "file";
  };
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
  if (!data || data.length === 0) return <ErrorLine error={error} />;
  return (
    <div className="small">
      <h3>Results</h3>
      <ul className="list">
        {data.map((f) => (
          <li key={f.path}>
            {kind(f.path) === "file" || kind(f.path) === "pdf" ? (
              <a href={url(f.path)} target="_blank" rel="noopener">{f.path}</a>
            ) : (
              <button className="link" onClick={() => show(f.path)} aria-expanded={open === f.path}>{f.path}</button>
            )}{" "}
            <span className="muted">{size(f.bytes)} · {when(f.modified_ms)}</span>{" "}
            <a href={url(f.path)} download>Download</a>
            {open === f.path && kind(f.path) === "image" && <div><img src={url(f.path)} alt={f.path} className="preview" /></div>}
            {open === f.path && kind(f.path) === "text" && (/\.(md|markdown)$/i.test(f.path) && text !== null
              ? <div className="card"><Markdown text={text} /></div>
              : <pre className="doc">{text ?? "Loading…"}</pre>)}
          </li>
        ))}
      </ul>
    </div>
  );
}

function CommentBox({ slug, id, done }: { slug: string; id: string; done: () => void }) {
  const [body, setBody] = useState("");
  const act = useAction();
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(() => co(slug)("POST", `/tasks/${id}/comments`, { body }), () => {
      setBody("");
      done();
    });
  };
  return (
    <form onSubmit={submit} className="form">
      <label className="sr-only" htmlFor="comment">Comment</label>
      <textarea id="comment" value={body} onChange={(e) => setBody(e.target.value)} rows={3} placeholder="Write a comment; @name wakes that agent" required />
      <ErrorLine error={act.error} />
      <button type="submit" disabled={act.busy}>Comment</button>
    </form>
  );
}

function RunItem({ slug, run, agent, done }: { slug: string; run: Run; agent?: string; done: () => void }) {
  const [open, setOpen] = useState(run.status === "running");
  const act = useAction();
  const stop = () => act.run(() => co(slug)("POST", `/runs/${run.id}/stop`), done);
  return (
    <li className="card">
      <div className="row wrap">
        <strong>@{agent ?? "agent"}</strong>
        <Badge value={run.status === "finished" ? run.outcome : run.status} />
        <span className="muted small">{run.trigger} · {when(run.started_ms ?? run.created_ms)}</span>
        <span className="spacer" />
        {run.status === "running" && <button className="danger" onClick={stop} disabled={act.busy}>Stop</button>}
        {run.status !== "queued" && <button className="link" onClick={() => setOpen(!open)} aria-expanded={open}>{open ? "Hide" : "Show"} protocol</button>}
      </div>
      {run.outcome_detail && <p className="small muted pre">{run.outcome_detail.slice(0, 500)}</p>}
      <ErrorLine error={act.error} />
      {open && <Protocol slug={slug} run={run} />}
    </li>
  );
}

/// The run's stream, polled every second while it runs (spec §15: live view).
function Protocol({ slug, run }: { slug: string; run: Run }) {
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
        const evs: { seq: number; event: string }[] = await co(slug)("GET", `/runs/${run.id}/events?after=${after.current}&limit=500`);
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
  }, [slug, run.id, run.status]);
  useEffect(() => {
    box.current?.scrollTo({ top: box.current.scrollHeight });
  }, [lines]);
  return (
    <div className="protocol" ref={box} aria-live="polite">
      {lines.length === 0 && (
        <span className="muted">{run.status === "finished" ? "No protocol (older protocols are removed after a while)." : "No output yet."}</span>
      )}
      {lines.map((l, i) => <div key={i} className={`l-${l.kind}`}>{l.text}</div>)}
    </div>
  );
}
