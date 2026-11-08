import { useEffect, useRef, useState } from "react";
import { annotate, ApiError, co, type Agent, type Doc, type DocComment, type DocRevision, type DocSummary, type Member, type Project } from "../api";
import { useHotkeys } from "../hotkeys";
import { Markdown } from "../markdown";
import { href } from "../router";
import { usePoll } from "../poll";
import { Avatar, Button, Empty, ErrorLine, Modal, Pane, useAction, useDraft, usePhone, useShell, useToast, when } from "./common";
import "./Docs.css";

export const pages = (n: number) => `${n} ${n === 1 ? "page" : "pages"}`;

/// The source text a selection of the rendered page stands for: the selection as-is, or with its
/// whitespace matched loosely (rendered paragraphs join lines). Null when Markdown marks lie in between.
export function sourcePassage(body: string, selected: string): string | null {
  const q = selected.trim().slice(0, 2000);
  if (!q) return null;
  if (body.includes(q)) return q;
  const words = q.split(/\s+/).map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  return new RegExp(words.join("\\s+")).exec(body)?.[0] ?? null;
}

/// Rows of the docs list, in ls -l columns on wide screens; the row under the cursor is filled.
export function DocRows(
  { docs, owner, cur, link, onFocus }:
  { docs: DocSummary[]; owner: (d: DocSummary) => string; cur: string | null; link: (id: string) => string; onFocus?: (i: number) => void },
) {
  return (
    <div className="list doclist">
      <div className="dochead" aria-hidden="true"><span>title</span><span>belongs to</span><span>rev</span><span>updated</span></div>
      {docs.map((d, i) => (
        <a key={d.id} className="item" href={link(d.id)} data-doc={d.id} aria-current={d.id === cur} onFocus={() => onFocus?.(i)}>
          <span className="fill">{d.title}</span>
          <span className="docmeta"><span>{owner(d)}</span><span>rev {d.revision}</span><span>{when(d.updated_ms)}</span></span>
        </a>
      ))}
    </div>
  );
}

/// The company's documents (spec §4): search, filter by project, a j/k cursor, new page in a popup.
export function Docs({ slug }: { slug: string }) {
  const call = co(slug);
  const { role } = useShell();
  const viewer = role === "viewer";
  const toast = useToast();
  const [q, setQ] = useDraft(`docs-search:${slug}`);
  const term = q.trim();
  const { data: fresh, error } = usePoll(
    async () => {
      const [docs, projects] = await Promise.all([
        call("GET", `/documents${term ? `?q=${encodeURIComponent(term)}` : ""}`) as Promise<DocSummary[]>,
        (call("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
      ]);
      return { docs, projects };
    },
    30_000,
    [slug, term],
  );
  // A new search starts from no data: keep showing the last list until its answer is in.
  const last = useRef(fresh);
  if (fresh) last.current = fresh;
  const data = fresh ?? last.current;
  const names = new Map((data?.projects ?? []).map((p) => [p.id, p.name]));
  const owner = (d: DocSummary) => (d.project_id ? names.get(d.project_id) ?? "a project" : "the company");

  // Project filter: only owners that have pages; it combines with the search.
  const [proj, setProj] = useState<string | null>(null);
  const all = data?.docs ?? [];
  const owners = [...new Map(all.map((d) => [d.project_id ?? "", owner(d)])).entries()];
  const cur = owners.some(([id]) => id === proj) ? proj : null;
  const shown = all.filter((d) => cur === null || (d.project_id ?? "") === cur);

  const [sel, setSel] = useState<{ id: string | null; i: number }>({ id: null, i: 0 });
  const found = shown.findIndex((d) => d.id === sel.id);
  const index = found >= 0 ? found : Math.min(sel.i, shown.length - 1);
  const selected = shown[index] ?? null;
  const focusRow = useRef(false);
  useEffect(() => {
    if (!focusRow.current) return;
    focusRow.current = false;
    if (selected) document.querySelector<HTMLElement>(`[data-doc="${CSS.escape(selected.id)}"]`)?.focus();
  });
  const pick = (i: number, focus: boolean) => {
    const d = shown[i];
    if (!d) return;
    setSel({ id: d.id, i });
    focusRow.current = focus;
  };

  const [adding, setAdding] = useState(false);
  const search = useRef<HTMLInputElement>(null);
  useHotkeys([
    { key: "/", text: "search", status: true, run: () => search.current?.focus() },
    { key: "j/k", text: "move", status: true, run: (k) => pick(Math.max(0, Math.min(shown.length - 1, index + (k === "j" ? 1 : -1))), !!document.activeElement?.closest("[data-doc]")) },
    { key: "enter", text: "open", status: true, run: () => { if (selected) location.hash = href({ view: "doc", slug, id: selected.id }); } },
    ...(viewer ? [] : [{ key: "n", text: "new page", status: true, run: () => setAdding(true) }]),
  ]);

  return (
    <Pane name="docs" h1 title={`docs${data ? ` · ${pages(shown.length)}` : ""}`} className="flush full">
      <div className="tools">
        <input ref={search} className="docsearch" type="search" value={q} placeholder="Search titles and text" aria-label="Search titles and text"
          autoComplete="off" onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              if (selected) pick(index, true);
              else toast("Nothing found.");
            }
            if (e.key === "Escape" && q) setQ("");
          }} />
        {!viewer && <Button variant="primary" onClick={() => setAdding(true)}>[n] New page</Button>}
        {owners.length > 1 && (
          <span className="docseg" role="group" aria-label="Belongs to">
            <button type="button" aria-pressed={cur === null} onClick={() => setProj(null)}>all <span className="muted">{all.length}</span></button>
            {owners.map(([id, name]) => (
              <button key={id} type="button" aria-pressed={cur === id} onClick={() => setProj(id)}>
                {name} <span className="muted">{all.filter((d) => (d.project_id ?? "") === id).length}</span>
              </button>
            ))}
          </span>
        )}
        <span className="fhint">{viewer ? "/ search · j/k move" : "/ search · j/k move · n new"}</span>
      </div>
      <ErrorLine error={error} />
      {data && shown.length === 0 && (
        term || cur !== null ? (
          <Empty title={`Nothing found${cur !== null ? ` in ${owners.find(([id]) => id === cur)?.[1]}` : ""}.`}
            hint={`Try another word${cur !== null ? ", or all" : ""}.`}
            action={!viewer && <Button variant="primary" onClick={() => setAdding(true)}>+ New page</Button>} />
        ) : (
          <Empty title="No documents yet." hint={viewer ? undefined : "Press n to write the first page."}
            action={!viewer && <Button variant="primary" onClick={() => setAdding(true)}>+ New page</Button>} />
        )
      )}
      {shown.length > 0 && (
        <DocRows docs={shown} owner={owner} cur={selected?.id ?? null} link={(id) => href({ view: "doc", slug, id })}
          onFocus={(i) => setSel({ id: shown[i].id, i })} />
      )}
      {adding && <NewDoc slug={slug} projects={data?.projects ?? []} project={cur} suggest={shown.length ? "" : term} close={() => setAdding(false)} />}
    </Pane>
  );
}

function NewDoc({ slug, projects, project, suggest, close }: { slug: string; projects: Project[]; project: string | null; suggest: string; close: () => void }) {
  const [title, setTitle] = useDraft(`doc-new:${slug}`, suggest);
  const [owner, setOwner] = useState(project ?? "");
  const act = useAction();
  const submit = () =>
    act.run(async () => {
      const d: Doc = await co(slug)("POST", "/documents", { title, project_id: owner || null });
      setTitle("");
      location.hash = href({ view: "doc", slug, id: d.id });
    });
  return (
    <Modal title="new page" onClose={close} narrow>
      <form className="grid2" onSubmit={(e) => { e.preventDefault(); submit(); }}>
        <label>Title <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={200} required autoFocus /></label>
        <label>Belongs to
          <select value={owner} onChange={(e) => setOwner(e.target.value)}>
            <option value="">the company</option>
            {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        </label>
        <ErrorLine error={act.error} />
        <div className="row full">
          <Button variant="primary" type="submit" disabled={act.busy}>Create</Button>
          <Button onClick={close}>Cancel</Button>
        </div>
      </form>
    </Modal>
  );
}

interface DocDetail {
  document: Doc;
  comments: DocComment[];
  tasks: { id: string; title: string }[];
}

type Who = (kind: string, id: string | null) => string;
const MAC = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);
const SAVE_KEY = MAC ? "⌘S" : "ctrl+S";
const NOT_ONE = "Select text inside one paragraph or list item to comment on it.";

/// One page: rendered Markdown, editing in the pane with conflict detection, passage comments, revisions, linked tasks.
export function DocView({ slug, id }: { slug: string; id: string }) {
  const call = co(slug);
  const { role } = useShell();
  const viewer = role === "viewer";
  const toast = useToast();
  const phone = usePhone();
  const [editing, setEditing] = useState(false);
  const { data, error, reload } = usePoll(
    async () => {
      const [detail, members, agents, projects] = await Promise.all([
        call("GET", `/documents/${id}`) as Promise<DocDetail>,
        (call("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
        (call("GET", "/agents") as Promise<Agent[]>).catch(() => [] as Agent[]),
        (call("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
      ]);
      return { ...detail, members, agents, projects };
    },
    // No background reload while editing: the editor keeps its base revision.
    editing ? 0 : 15_000,
    [slug, id],
  );

  // The selected passage: shown as a Comment button at the selection; c or the button puts it in the comment form.
  const article = useRef<HTMLElement>(null);
  const [sel, setSel] = useState<{ q: string | null; x: number; y: number } | null>(null);
  const body = data?.document.body ?? "";
  useEffect(() => {
    const on = () => {
      const s = getSelection();
      const a = article.current;
      if (!s || s.isCollapsed || !a || !a.contains(s.anchorNode) || !a.contains(s.focusNode) || !s.toString().trim()) return setSel(null);
      const r = s.getRangeAt(0).getBoundingClientRect();
      setSel({ q: sourcePassage(body, s.toString()), x: r.left, y: r.bottom });
    };
    document.addEventListener("selectionchange", on);
    return () => document.removeEventListener("selectionchange", on);
  }, [body]);
  const [quote, setQuote] = useState("");
  const commentBox = useRef<HTMLTextAreaElement>(null);
  const takeQuote = () => {
    if (!sel) return toast("Select a passage in the text to comment on it.");
    if (!sel.q) return toast(NOT_ONE);
    setQuote(sel.q);
    setSel(null);
    getSelection()?.removeAllRanges();
    setTimeout(() => commentBox.current?.focus());
  };

  const back = href({ view: "docs", slug });
  const startEdit = () => reload().then(() => setEditing(true));
  useHotkeys(editing ? [] : [
    ...(viewer ? [] : [
      { key: "e", text: "edit", status: true, run: () => { if (data) startEdit(); } },
      { key: "c", text: "comment", status: true, run: takeQuote },
    ]),
    { key: "esc", text: "docs", status: true, run: () => (location.hash = back) },
  ]);

  if (!data) {
    return (
      <Pane name="doc" h1 title="doc" className="grow">
        <ErrorLine error={error} />
        {!error && <p className="muted">Loading…</p>}
        <a className="docback" href={back}>esc ← docs</a>
      </Pane>
    );
  }
  const d = data.document;
  const people = new Map(data.members.map((m) => [m.user_id, m.name]));
  const bots = new Map(data.agents.map((a) => [a.id, a.name]));
  const who: Who = (kind, aid) => (kind === "human" ? people.get(aid ?? "") ?? "a person" : kind === "agent" ? bots.get(aid ?? "") ?? "an agent" : kind);
  const ownerName = d.project_id ? data.projects.find((p) => p.id === d.project_id)?.name ?? "a project" : "the company";
  const comments = annotate(data.comments, d.body);
  const open = comments.filter((c) => !c.resolved_ms);
  const done = comments.filter((c) => c.resolved_ms);

  return (
    <>
      <Pane name="doc" h1 title={<>{d.title} <span className="muted">· {ownerName} · rev {d.revision} · {when(d.updated_ms)}</span></>} className="grow docpane">
        <div className="tools">
          {!viewer && !editing && <Button onClick={startEdit}>[e] Edit</Button>}
          <a className="docback" href={back}>esc ← docs</a>
          {!editing && phone && (
            <button type="button" className="doclink" onClick={() => document.querySelector<HTMLElement>("[data-pane='comments']")?.scrollIntoView()}>
              {open.length ? `${open.length} comment${open.length === 1 ? "" : "s"}` : "comments"} ↓
            </button>
          )}
        </div>
        <ErrorLine error={error} />
        {editing ? (
          <Editor key={d.id} slug={slug} doc={d} reopen={() => setEditing(true)}
            close={(saved) => { setEditing(false); reload(); if (saved) toast(`Saved as rev ${saved}.`); }} />
        ) : (
          <>
            <article ref={article} className="doc-text">
              {d.body.trim() ? <Markdown text={d.body} /> : <Empty title="This page is empty." hint={viewer ? undefined : "Press e to write it."} />}
            </article>
            {!viewer && d.body.trim() && <p className="muted">Select a passage to comment on it<span className="kbd">, then press c</span>.</p>}
          </>
        )}
      </Pane>
      <div className="col side">
        <Pane name="attached" title="attached to">
          {data.tasks.length === 0 ? <p className="muted">No tasks. Attach this page from a task.</p> : (
            <div className="stack gap2">
              {data.tasks.map((t) => <a key={t.id} className="vio doctask" href={href({ view: "task", slug, id: t.id })}>{t.title}</a>)}
            </div>
          )}
        </Pane>
        <Pane name="comments" title={`comments ${open.length}`} className="doccomments">
          {open.length === 0 && <p className="muted">{comments.length ? "No open comments." : "No comments yet."}</p>}
          {open.map((c) => <CommentItem key={c.id} slug={slug} doc={id} c={c} who={who(c.author_kind, c.author_id)} viewer={viewer} done={reload} />)}
          {done.length > 0 && (
            <details className="more">
              <summary>{done.length} resolved</summary>
              {done.map((c) => <CommentItem key={c.id} slug={slug} doc={id} c={c} who={who(c.author_kind, c.author_id)} viewer done={reload} />)}
            </details>
          )}
          {viewer ? <p className="muted">Viewers can read only.</p> : quote ? (
            <CommentForm slug={slug} id={id} quote={quote} box={commentBox} close={(sent) => { setQuote(""); if (sent) reload(); }} />
          ) : (
            // Backend gap: a comment always quotes a passage (documents::add_comment); comments on the whole page do not exist yet.
            <p className="muted">Select a passage in the text to comment on it. Comments on the whole page are not available yet.</p>
          )}
        </Pane>
        <Revisions slug={slug} id={id} current={d.revision} who={who} />
      </div>
      {sel && !viewer && !editing && (
        <div className={phone ? "selpop dock" : "selpop"} style={phone ? undefined : { left: Math.max(16, sel.x), top: sel.y + 6 }}
          onMouseDown={(e) => e.preventDefault()}>
          {sel.q
            ? <Button variant="primary" onClick={takeQuote}><span className="kbd">[c] </span>Comment on “{sel.q.length > 40 ? `${sel.q.slice(0, 40)}…` : sel.q}”</Button>
            : <span className="warn">{NOT_ONE}</span>}
        </div>
      )}
    </>
  );
}

/// The editor inside the doc pane. Title and text are drafts per page and base revision, so they survive a remount
/// but never land on a newer revision without the conflict check.
function Editor({ slug, doc, close, reopen }: { slug: string; doc: Doc; close: (saved?: number) => void; reopen: () => void }) {
  const toast = useToast();
  // The revision this edit started from: a reload of the page underneath must not move it.
  const [base] = useState(doc.revision);
  const [title, setTitle] = useDraft(`doc-title:${doc.id}@${base}`, doc.title);
  const [body, setBody] = useDraft(`doc-text:${doc.id}@${base}`, doc.body);
  // After a conflict: the version saved meanwhile, which the next save is based on.
  const [theirs, setTheirs] = useState<Doc | null>(null);
  const act = useAction();
  const call = co(slug);
  const form = useRef<HTMLFormElement>(null);
  const save = () => {
    if (act.busy) return;
    const from = theirs?.revision ?? base;
    act.run(async () => {
      try {
        const d: Doc = await call("PUT", `/documents/${doc.id}`, { title, body, base_revision: from });
        setTitle("");
        setBody("");
        close(d.revision);
      } catch (err) {
        if (err instanceof ApiError && err.status === 409) setTheirs(((await call("GET", `/documents/${doc.id}`)) as DocDetail).document);
        throw err;
      }
    });
  };
  // Cancel drops the drafts; [u] Undo brings the editor back with them.
  const cancel = () => {
    const kept = { title, body };
    setTitle("");
    setBody("");
    close();
    if (kept.title !== doc.title || kept.body !== doc.body) {
      toast("Edit discarded.", () => {
        setTitle(kept.title);
        setBody(kept.body);
        reopen();
      });
    }
  };
  // The save key is handled here (the registry skips modifier keys); the entry puts it in the status line and help.
  useHotkeys([
    { key: SAVE_KEY, text: "save", status: true, run: save },
    { key: "esc", text: "cancel", status: true, run: cancel },
  ]);
  return (
    <form ref={form} className="stack" onSubmit={(e) => { e.preventDefault(); save(); }}
      onKeyDown={(e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
          e.preventDefault();
          save();
        }
      }}>
      <label>Title <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={200} required /></label>
      <label>Text (Markdown)
        <textarea className="doc-ed" value={body} onChange={(e) => setBody(e.target.value)} rows={Math.max(12, body.split("\n").length + 2)} autoFocus />
        <span className="hint">Opened at rev {base}.</span>
      </label>
      <ErrorLine error={act.error} />
      {theirs && (
        <div className="stack doc-theirs" role="alert">
          <strong className="warn">Saved meanwhile (rev {theirs.revision}): {theirs.title}</strong>
          <p className="muted">Merge what you need into your text above; saving now replaces this version.</p>
          <pre className="code">{theirs.body}</pre>
        </div>
      )}
      <div className="row wrap">
        <Button variant="primary" type="submit" disabled={act.busy}>{theirs ? "Save merged text" : "Save"}</Button>
        <Button onClick={cancel}>Cancel</Button>
        <span className="fhint">{SAVE_KEY} save · esc cancel</span>
      </div>
    </form>
  );
}

function CommentForm(
  { slug, id, quote, box, close }:
  { slug: string; id: string; quote: string; box: React.RefObject<HTMLTextAreaElement | null>; close: (sent: boolean) => void },
) {
  const [body, setBody] = useDraft(`doc-comment:${id}:${quote}`);
  const act = useAction();
  const submit = () =>
    act.run(async () => {
      await co(slug)("POST", `/documents/${id}/comments`, { quote, body });
      setBody("");
      close(true);
    });
  return (
    <form className="stack" onSubmit={(e) => { e.preventDefault(); submit(); }}>
      <div className="row docquote">
        <blockquote className="code">“{quote}”</blockquote>
        <Button aria-label="Drop the passage" onClick={() => close(false)}><span aria-hidden="true">×</span></Button>
      </div>
      <label>Comment on this passage
        <textarea ref={box} className="prose" value={body} onChange={(e) => setBody(e.target.value)} rows={3} required />
      </label>
      <ErrorLine error={act.error} />
      <div><Button variant="primary" type="submit" disabled={act.busy}>Comment</Button></div>
    </form>
  );
}

export function CommentItem(
  { slug, doc, c, who, viewer, done }:
  { slug: string; doc: string; c: DocComment & { outdated: boolean }; who: string; viewer: boolean; done: () => unknown },
) {
  const act = useAction();
  return (
    <div className="stack doccmt">
      <blockquote className="code">“{c.quote}”</blockquote>
      <p className="prose pre">{c.body}</p>
      <div className="row wrap muted">
        <Avatar name={who} agent={c.author_kind === "agent"} size={14} />
        <span>{who} · {when(c.created_ms)} · rev {c.revision}</span>
        {c.outdated && <span className="chip warn">passage changed</span>}
        {/* Backend gap: resolved comments cannot be reopened (only POST …/resolve exists). */}
        {!viewer && !c.resolved_ms && (
          <Button size="sm" disabled={act.busy} onClick={() => act.run(() => co(slug)("POST", `/documents/${doc}/comments/${c.id}/resolve`), done)}>Resolve</Button>
        )}
      </div>
      <ErrorLine error={act.error} />
    </div>
  );
}

function Revisions({ slug, id, current, who }: { slug: string; id: string; current: number; who: Who }) {
  const [open, setOpen] = useState(false);
  const [shown, setShown] = useState<DocRevision | null>(null);
  const { data, error } = usePoll(
    () => (open ? (co(slug)("GET", `/documents/${id}/revisions`) as Promise<DocRevision[]>) : Promise.resolve([])),
    0,
    [slug, id, open, current],
  );
  const act = useAction();
  return (
    <Pane name="revisions" title="revisions">
      <div><Button onClick={() => setOpen(!open)} aria-expanded={open}>{open ? "Hide" : "Show"} revisions</Button></div>
      <ErrorLine error={error ?? act.error} />
      {open && data && (
        <div className="docrevs">
          {data.map((r) => (
            <div key={r.revision} className="stack gap2">
              <div className="row">
                <span className="vio">rev {r.revision}</span>
                <span className="fill">{who(r.author_kind, r.author_id)} · {when(r.created_ms)}</span>
                <Button size="sm" onClick={() => shown?.revision === r.revision
                  ? setShown(null)
                  : act.run(async () => setShown(await co(slug)("GET", `/documents/${id}/revisions/${r.revision}`)))}>
                  {shown?.revision === r.revision ? "Close" : "Open"}
                </Button>
              </div>
              {shown?.revision === r.revision && (
                <div className="stack">
                  <strong>Revision {shown.revision}: {shown.title}</strong>
                  <pre className="code docsrc">{shown.body}</pre>
                </div>
              )}
            </div>
          ))}
        </div>
      )}
    </Pane>
  );
}
