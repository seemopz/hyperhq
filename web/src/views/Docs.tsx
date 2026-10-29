import { useRef, useState } from "react";
import { annotate, ApiError, co, type Doc, type DocComment, type DocRevision, type DocSummary } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { Button, Card, Empty, ErrorLine, Page, PageHeader, Row, Rows, Section, useAction, when } from "./common";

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
  const [adding, setAdding] = useState(false);
  const projectName = new Map((data?.projects ?? []).map((p) => [p.id, p.name]));
  return (
    <Page kind="list">
      <PageHeader title="Docs" actions={<>
        <label className="sr-only" htmlFor="doc-search">Search documents</label>
        <input id="doc-search" type="search" placeholder="Search titles and text" value={q} onChange={(e) => setQ(e.target.value)} />
        <Button variant="primary" onClick={() => setAdding(!adding)} aria-expanded={adding}>New page</Button>
      </>} />
      {/* Outside `data`: a search reloads the list and must not throw away a title being typed. */}
      {adding && <NewDoc slug={slug} projects={data?.projects ?? []} done={reload} cancel={() => setAdding(false)} />}
      <ErrorLine error={error} />
      {data && data.docs.length === 0 && <Empty title={q ? "Nothing found." : "No documents yet."} />}
      {data && data.docs.length > 0 && (
        <Rows>
          {data.docs.map((d) => (
            <Row key={d.id} href={href({ view: "doc", slug, id: d.id })} title={d.title}
              meta={<>{d.project_id ? projectName.get(d.project_id) ?? "project" : "company"} · rev {d.revision} · {when(d.updated_ms)}</>} />
          ))}
        </Rows>
      )}
    </Page>
  );
}

function NewDoc({ slug, projects, done, cancel }: { slug: string; projects: Project[]; done: () => void; cancel: () => void }) {
  const [title, setTitle] = useState("");
  const [project, setProject] = useState("");
  const act = useAction();
  const submit = () =>
    act.run(
      async () => {
        const d: Doc = await co(slug)("POST", "/documents", { title, project_id: project || null });
        location.hash = href({ view: "doc", slug, id: d.id });
      },
      done,
    );
  return (
    <Card title="New page" onSubmit={submit}>
      <label>Title <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={200} required /></label>
      <label>Belongs to
        <select value={project} onChange={(e) => setProject(e.target.value)}>
          <option value="">the company</option>
          {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select>
      </label>
      <ErrorLine error={act.error} />
      <div className="row">
        <Button variant="primary" type="submit" disabled={act.busy}>Create</Button>
        <Button onClick={cancel}>Cancel</Button>
      </div>
    </Card>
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
    <Page kind="detail">
      <PageHeader back={{ href: href({ view: "docs", slug }), label: "Docs" }} title={d.title}
        meta={<>rev {d.revision} · {when(d.updated_ms)}</>}
        actions={!editing && <Button onClick={() => reload().then(() => setEditing(true))}>Edit</Button>} />
      <div className="detail">
        <div className="detail-main">
          {editing ? (
            <Editor slug={slug} doc={d} done={() => { setEditing(false); reload(); }} />
          ) : (
            <>
              <ErrorLine error={error} />
              <Card>
                <div className="pre doc-body" ref={bodyRef} onMouseUp={pick} onTouchEnd={pick}>
                  {d.body || <span className="meta">Empty page.</span>}
                </div>
                <p className="hint">Select a passage to comment on it.</p>
              </Card>
            </>
          )}
          <Section title="Comments">
            {quote && <CommentForm slug={slug} id={id} quote={quote} done={() => { setQuote(""); reload(); }} />}
            {data.comments.length === 0 && <p className="hint">No comments.</p>}
            <ol className="thread">
              {annotate(data.comments, d.body).map((c) => (
                <PassageComment key={c.id} slug={slug} doc={id} c={c} who={author(c.author_kind, c.author_id)} done={reload} />
              ))}
            </ol>
          </Section>
          <Revisions slug={slug} id={id} current={d.revision} who={author} />
        </div>
        <aside className="card props">
          <Section title="Attached to">
            {data.tasks.length === 0 && <p className="hint">No tasks.</p>}
            <Rows>
              {data.tasks.map((t) => <Row key={t.id} href={href({ view: "task", slug, id: t.id })} title={t.title} />)}
            </Rows>
          </Section>
        </aside>
      </div>
    </Page>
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
  const save = () => {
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
    <Card onSubmit={save}>
      <label>Title <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={200} required /></label>
      <label>Text (Markdown)
        <textarea value={body} onChange={(e) => setBody(e.target.value)} rows={20} className="code" />
      </label>
      <ErrorLine error={act.error} />
      {theirs && (
        <div className="card">
          <strong>Saved meanwhile (rev {theirs.revision}): {theirs.title}</strong>
          <p className="hint">Merge what you need into your text above; saving now replaces this version.</p>
          <div className="pre">{theirs.body}</div>
        </div>
      )}
      <div className="row">
        <Button variant="primary" type="submit" disabled={act.busy}>{theirs ? "Save merged text" : "Save"}</Button>
        <Button onClick={done}>Cancel</Button>
      </div>
    </Card>
  );
}

function CommentForm({ slug, id, quote, done }: { slug: string; id: string; quote: string; done: () => void }) {
  const [body, setBody] = useState("");
  const act = useAction();
  const submit = () => act.run(() => co(slug)("POST", `/documents/${id}/comments`, { quote, body }), done);
  return (
    <Card onSubmit={submit}>
      <blockquote className="pre">{quote}</blockquote>
      <label className="sr-only" htmlFor="doc-comment">Comment</label>
      <textarea id="doc-comment" value={body} onChange={(e) => setBody(e.target.value)} rows={3} placeholder="Your comment on this passage" required />
      <ErrorLine error={act.error} />
      <div className="row">
        <Button variant="primary" type="submit" disabled={act.busy}>Comment</Button>
        <Button onClick={done}>Cancel</Button>
      </div>
    </Card>
  );
}

function PassageComment(
  { slug, doc, c, who, done }: { slug: string; doc: string; c: DocComment & { outdated: boolean }; who: string; done: () => void },
) {
  const act = useAction();
  return (
    <li className={c.resolved_ms ? "comment resolved" : "comment"}>
      <div className="bubble">
        <blockquote className="pre">{c.quote}</blockquote>
        <div className="meta">
          <span>{who} · {when(c.created_ms)} · rev {c.revision}</span>
          {c.outdated && <span className="badge">passage changed</span>}
          {c.resolved_ms && <span>resolved</span>}
        </div>
        <div className="pre">{c.body}</div>
        {!c.resolved_ms && (
          <div className="row">
            <Button variant="ghost" size="sm" disabled={act.busy} onClick={() => act.run(() => co(slug)("POST", `/documents/${doc}/comments/${c.id}/resolve`), done)}>
              Resolve
            </Button>
          </div>
        )}
        <ErrorLine error={act.error} />
      </div>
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
    <Section title="Revisions" actions={
      <Button variant="ghost" size="sm" onClick={() => setOpen(!open)} aria-expanded={open}>{open ? "Hide" : "Show"} revisions</Button>
    }>
      <ErrorLine error={error ?? act.error} />
      {open && data && data.length > 0 && (
        <Rows>
          {data.map((r) => (
            <Row key={r.revision} title={r.title} meta={<>rev {r.revision} · {who(r.author_kind, r.author_id)} · {when(r.created_ms)}</>}
              trailing={<Button variant="ghost" size="sm" onClick={() => act.run(async () => setShown(await co(slug)("GET", `/documents/${id}/revisions/${r.revision}`)))}>Open</Button>} />
          ))}
        </Rows>
      )}
      {open && shown && (
        <div className="stack">
          <div className="row"><strong>Revision {shown.revision}: {shown.title}</strong><span className="spacer" /><Button variant="ghost" size="sm" onClick={() => setShown(null)}>Close</Button></div>
          <div className="pre">{shown.body}</div>
        </div>
      )}
    </Section>
  );
}
