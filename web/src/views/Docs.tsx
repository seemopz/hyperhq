import { useRef, useState } from "react";
import { annotate, ApiError, co, type Doc, type DocComment, type DocRevision, type DocSummary } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { ErrorLine, useAction, when } from "./common";

interface Project {
  id: string;
  name: string;
}

/// The company's documents (spec §4): search, list, new page.
export function Docs({ slug }: { slug: string }) {
  const call = co(slug);
  const [q, setQ] = useState("");
  const { data, error, reload } = usePoll(
    async () => {
      const [docs, projects] = await Promise.all([
        call("GET", `/documents${q.trim() ? `?q=${encodeURIComponent(q.trim())}` : ""}`) as Promise<DocSummary[]>,
        (call("GET", "/projects") as Promise<Project[]>).catch(() => []),
      ]);
      return { docs, projects };
    },
    30_000,
    [slug, q],
  );
  const projectName = new Map((data?.projects ?? []).map((p) => [p.id, p.name]));
  return (
    <section>
      <h2>Docs</h2>
      <label className="sr-only" htmlFor="doc-search">Search documents</label>
      <input id="doc-search" type="search" placeholder="Search titles and text" value={q} onChange={(e) => setQ(e.target.value)} />
      <ErrorLine error={error} />
      {data && data.docs.length === 0 && <p className="muted">{q ? "Nothing found." : "No documents yet."}</p>}
      <ul className="list">
        {data?.docs.map((d) => (
          <li key={d.id}>
            <a href={href({ view: "doc", slug, id: d.id })}>{d.title}</a>{" "}
            <span className="muted small">
              {d.project_id ? projectName.get(d.project_id) ?? "project" : "company"} · rev {d.revision} · {when(d.updated_ms)}
            </span>
          </li>
        ))}
      </ul>
      {/* Outside `data`: a search reloads the list and must not throw away a title being typed. */}
      <NewDoc slug={slug} projects={data?.projects ?? []} done={reload} />
    </section>
  );
}

function NewDoc({ slug, projects, done }: { slug: string; projects: Project[]; done: () => void }) {
  const [title, setTitle] = useState("");
  const [project, setProject] = useState("");
  const act = useAction();
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(
      async () => {
        const d: Doc = await co(slug)("POST", "/documents", { title, project_id: project || null });
        location.hash = href({ view: "doc", slug, id: d.id });
      },
      done,
    );
  };
  return (
    <form onSubmit={submit} className="form card">
      <h3>New page</h3>
      <label>Title <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={200} required /></label>
      <label>Belongs to
        <select value={project} onChange={(e) => setProject(e.target.value)}>
          <option value="">the company</option>
          {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select>
      </label>
      <ErrorLine error={act.error} />
      <button type="submit" disabled={act.busy}>Create</button>
    </form>
  );
}

interface DocDetail {
  document: Doc;
  comments: DocComment[];
  tasks: { id: string; title: string }[];
}

/// One page: text, editing with conflict detection, passage comments, revisions, linked tasks.
export function DocView({ slug, id }: { slug: string; id: string }) {
  const call = co(slug);
  const [editing, setEditing] = useState(false);
  const { data, error, reload } = usePoll(
    async () => {
      const [detail, members] = await Promise.all([
        call("GET", `/documents/${id}`) as Promise<DocDetail>,
        (call("GET", "/members") as Promise<{ user_id: string; name: string }[]>).catch(() => []),
      ]);
      return { ...detail, members };
    },
    // No background reload while editing: the editor keeps its base revision.
    editing ? 0 : 15_000,
    [slug, id],
  );
  const [quote, setQuote] = useState("");
  const bodyRef = useRef<HTMLDivElement>(null);
  if (!data) return <ErrorLine error={error} />;
  const d = data.document;
  const people = new Map(data.members.map((m) => [m.user_id, m.name]));
  const author = (kind: string, id: string | null) => (kind === "human" ? people.get(id ?? "") ?? "a person" : kind === "agent" ? "an agent" : kind);
  // The selected passage, if it lies inside the page text.
  const pick = () => {
    const sel = getSelection();
    if (!sel || sel.isCollapsed || !bodyRef.current?.contains(sel.anchorNode)) return;
    const text = sel.toString();
    if (text.trim() && d.body.includes(text)) setQuote(text);
  };
  return (
    <section>
      <p><a href={href({ view: "docs", slug })}>← Docs</a></p>
      {editing ? (
        <Editor slug={slug} doc={d} done={() => { setEditing(false); reload(); }} />
      ) : (
        <>
          <div className="row wrap">
            <h2>{d.title}</h2>
            <span className="muted small">rev {d.revision} · {when(d.updated_ms)}</span>
            <span className="spacer" />
            <button onClick={() => reload().then(() => setEditing(true))}>Edit</button>
          </div>
          <ErrorLine error={error} />
          <div className="pre card doc-body" ref={bodyRef} onMouseUp={pick} onTouchEnd={pick}>
            {d.body || <span className="muted">Empty page.</span>}
          </div>
          <p className="muted small">Select a passage to comment on it.</p>
        </>
      )}
      {quote && <CommentForm slug={slug} id={id} quote={quote} done={() => { setQuote(""); reload(); }} />}
      <h3>Comments</h3>
      {data.comments.length === 0 && <p className="muted">No comments.</p>}
      <ol className="thread">
        {annotate(data.comments, d.body).map((c) => (
          <PassageComment key={c.id} slug={slug} doc={id} c={c} who={author(c.author_kind, c.author_id)} done={reload} />
        ))}
      </ol>
      {data.tasks.length > 0 && (
        <>
          <h3>Attached to</h3>
          <ul className="list">
            {data.tasks.map((t) => <li key={t.id}><a href={href({ view: "task", slug, id: t.id })}>{t.title}</a></li>)}
          </ul>
        </>
      )}
      <Revisions slug={slug} id={id} current={d.revision} who={author} />
    </section>
  );
}

function Editor({ slug, doc, done }: { slug: string; doc: Doc; done: () => void }) {
  const [title, setTitle] = useState(doc.title);
  const [body, setBody] = useState(doc.body);
  // The revision this edit started from: a reload of the page underneath must not move it.
  const [base] = useState(doc.revision);
  // After a conflict: the version saved meanwhile, which the next save is based on.
  const [theirs, setTheirs] = useState<Doc | null>(null);
  const act = useAction();
  const call = co(slug);
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    const from = theirs?.revision ?? base;
    act.run(async () => {
      try {
        await call("PUT", `/documents/${doc.id}`, { title, body, base_revision: from });
      } catch (err) {
        if (err instanceof ApiError && err.status === 409) setTheirs(((await call("GET", `/documents/${doc.id}`)) as DocDetail).document);
        throw err;
      }
    }, done);
  };
  return (
    <form onSubmit={save} className="form">
      <label>Title <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={200} required /></label>
      <label>Text (Markdown)
        <textarea value={body} onChange={(e) => setBody(e.target.value)} rows={20} className="code" />
      </label>
      <ErrorLine error={act.error} />
      {theirs && (
        <div className="card">
          <strong>Saved meanwhile (rev {theirs.revision}): {theirs.title}</strong>
          <p className="muted small">Merge what you need into your text above; saving now replaces this version.</p>
          <div className="pre">{theirs.body}</div>
        </div>
      )}
      <div className="row">
        <button type="submit" disabled={act.busy}>{theirs ? "Save merged text" : "Save"}</button>
        <button type="button" className="link" onClick={done}>Cancel</button>
      </div>
    </form>
  );
}

function CommentForm({ slug, id, quote, done }: { slug: string; id: string; quote: string; done: () => void }) {
  const [body, setBody] = useState("");
  const act = useAction();
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(() => co(slug)("POST", `/documents/${id}/comments`, { quote, body }), done);
  };
  return (
    <form onSubmit={submit} className="form card">
      <blockquote className="pre">{quote}</blockquote>
      <label className="sr-only" htmlFor="doc-comment">Comment</label>
      <textarea id="doc-comment" value={body} onChange={(e) => setBody(e.target.value)} rows={3} placeholder="Your comment on this passage" required />
      <ErrorLine error={act.error} />
      <div className="row">
        <button type="submit" disabled={act.busy}>Comment</button>
        <button type="button" className="link" onClick={done}>Cancel</button>
      </div>
    </form>
  );
}

function PassageComment(
  { slug, doc, c, who, done }: { slug: string; doc: string; c: DocComment & { outdated: boolean }; who: string; done: () => void },
) {
  const act = useAction();
  return (
    <li className={`comment${c.resolved_ms ? " muted" : ""}`}>
      <blockquote className="pre">{c.quote}</blockquote>
      <div className="muted small">
        {who} · {when(c.created_ms)} · rev {c.revision}
        {c.outdated && <> · <span className="badge">passage changed</span></>}
        {c.resolved_ms && <> · resolved</>}
      </div>
      <div className="pre">{c.body}</div>
      {!c.resolved_ms && (
        <button className="link" disabled={act.busy} onClick={() => act.run(() => co(slug)("POST", `/documents/${doc}/comments/${c.id}/resolve`), done)}>
          Resolve
        </button>
      )}
      <ErrorLine error={act.error} />
    </li>
  );
}

function Revisions({ slug, id, current, who }: { slug: string; id: string; current: number; who: (k: string, id: string | null) => string }) {
  const [open, setOpen] = useState(false);
  const [shown, setShown] = useState<DocRevision | null>(null);
  const { data, error } = usePoll(
    () => (open ? (co(slug)("GET", `/documents/${id}/revisions`) as Promise<DocRevision[]>) : Promise.resolve([])),
    0,
    [slug, id, open, current],
  );
  const act = useAction();
  return (
    <>
      <h3><button className="link" onClick={() => setOpen(!open)} aria-expanded={open}>{open ? "Hide" : "Show"} revisions</button></h3>
      <ErrorLine error={error ?? act.error} />
      {open && (
        <ol className="list">
          {data?.map((r) => (
            <li key={r.revision}>
              <button className="link" onClick={() => act.run(async () => setShown(await co(slug)("GET", `/documents/${id}/revisions/${r.revision}`)))}>
                rev {r.revision}
              </button>{" "}
              <span className="muted small">{r.title} · {who(r.author_kind, r.author_id)} · {when(r.created_ms)}</span>
            </li>
          ))}
        </ol>
      )}
      {open && shown && (
        <div className="card">
          <div className="row"><strong>Revision {shown.revision}: {shown.title}</strong><span className="spacer" /><button className="link" onClick={() => setShown(null)}>Close</button></div>
          <div className="pre">{shown.body}</div>
        </div>
      )}
    </>
  );
}
