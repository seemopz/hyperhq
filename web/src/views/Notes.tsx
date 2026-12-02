import { useState } from "react";
import { co, type Department, type Member, type Note, type Project, type Share } from "../api";
import { useHotkeys } from "../hotkeys";
import { Markdown } from "../markdown";
import { href } from "../router";
import { usePoll } from "../poll";
import { Button, Empty, ErrorLine, Key, Modal, Pane, useAction, useDraft, useToast, when } from "./common";
// The note page reads and edits like a doc page.
import "./Docs.css";

/// A note's name in lists: its first line with text, without heading marks.
export const noteTitle = (body: string) => body.split("\n").map((l) => l.replace(/^#+/, "").trim()).find(Boolean) ?? "empty note";

/// What a list row says after the title: whose it is, whether it is shared or became a task, and when it changed.
export const noteMeta = (n: Note) =>
  [!n.own && `shared by ${n.author}`, n.shares.length > 0 && "shared", n.task_id && "turned into task", when(n.updated_ms)].filter(Boolean).join(" · ");

export function NoteRows({ notes, cur }: { notes: Note[]; cur: string | null }) {
  return (
    <div className="list">
      {notes.map((n) => (
        <a key={n.id} className="item" href={href({ view: "note", id: n.id })} aria-current={n.id === cur}>
          <span className="fill">{noteTitle(n.body)}</span>
          <span className="muted">{noteMeta(n)}</span>
        </a>
      ))}
    </div>
  );
}

/// Your notes and the ones shared with you (org model spec §9): a j/k cursor, a new note in a popup.
export function Notes() {
  const { data, error } = usePoll(() => co("GET", "/notes") as Promise<Note[]>, 30_000, []);
  const notes = data ?? [];
  const [at, setAt] = useState(0);
  const index = Math.min(at, notes.length - 1);
  const [adding, setAdding] = useState(false);
  useHotkeys([
    { key: "j/k", text: "move", status: true, run: (k) => setAt(Math.max(0, Math.min(notes.length - 1, index + (k === "j" ? 1 : -1)))) },
    { key: "enter", text: "open", status: true, run: () => { if (notes[index]) location.hash = href({ view: "note", id: notes[index].id }); } },
    { key: "n", text: "new note", status: true, run: () => setAdding(true) },
  ]);
  const add = <Button variant="primary" onClick={() => setAdding(true)}>[n] New note</Button>;
  return (
    <Pane name="notes" h1 title={`notes${data ? ` · ${notes.length}` : ""}`} className="flush full">
      <div className="tools">
        {add}
        <span className="muted">Only you see a note until you share it. Agents never see notes.</span>
        <span className="fhint">j/k move · n new</span>
      </div>
      <ErrorLine error={error} />
      {data && notes.length === 0 && <Empty title="No notes yet." hint="Press n to write down an idea that is not a task yet." action={add} />}
      {notes.length > 0 && <NoteRows notes={notes} cur={notes[index]?.id ?? null} />}
      {adding && <NewNote close={() => setAdding(false)} />}
    </Pane>
  );
}

function NewNote({ close }: { close: () => void }) {
  const [body, setBody] = useDraft("note-new");
  const act = useAction();
  const submit = () =>
    act.run(async () => {
      const n: Note = await co("POST", "/notes", { body });
      setBody("");
      location.hash = href({ view: "note", id: n.id });
    });
  return (
    <Modal title="new note" onClose={close}>
      <form className="stack" onSubmit={(e) => { e.preventDefault(); submit(); }}>
        <label>Text (Markdown)
          <textarea className="doc-ed" value={body} onChange={(e) => setBody(e.target.value)} required autoFocus />
        </label>
        <ErrorLine error={act.error} />
        <div className="row">
          <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
          <Button onClick={close}>Cancel</Button>
        </div>
      </form>
    </Modal>
  );
}

/// What a note can be shared with or turned into a task in.
type Target = Share & { name: string; archived?: boolean };

/// One note. Its author edits, shares, deletes and turns it into a task; a reader only reads.
export function NoteView({ id }: { id: string }) {
  const toast = useToast();
  const [editing, setEditing] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const { data, error, reload } = usePoll(
    async () => {
      const note: Note = await co("GET", `/notes/${id}`);
      if (!note.own) return { note, targets: [] as Target[] };
      const [departments, projects, members] = await Promise.all([
        (co("GET", "/departments") as Promise<Department[]>).catch(() => [] as Department[]),
        (co("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
        (co("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
      ]);
      const targets: Target[] = [
        ...departments.map((d) => ({ kind: "department" as const, id: d.id, name: d.name })),
        // Archived ones keep their name on existing shares, but are not offered.
        ...projects.map((p) => ({ kind: "project" as const, id: p.id, name: p.name, archived: p.archived_ms != null })),
        ...members.map((m) => ({ kind: "user" as const, id: m.user_id, name: m.name })),
      ];
      return { note, targets };
    },
    // No background reload while editing: it would not change the draft, only what it is compared to.
    editing ? 0 : 30_000,
    [id],
  );
  const back = href({ view: "notes" });
  const note = data?.note;
  const act = useAction();
  useHotkeys(editing ? [] : [
    ...(note?.own ? [{ key: "e", text: "edit", status: true, run: () => setEditing(true) }] : []),
    { key: "esc", text: "notes", status: true, run: () => (location.hash = back) },
  ]);
  if (!note) {
    return (
      <Pane name="note" h1 title="note" className="grow">
        <ErrorLine error={error} />
        {!error && <p className="muted">Loading…</p>}
        <a className="docback" href={back}><Key k="esc" /> ← notes</a>
      </Pane>
    );
  }
  return (
    <>
      <Pane name="note" h1 title={<>{noteTitle(note.body)} <span className="muted">· {note.own ? "your note" : `shared by ${note.author}`} · {when(note.updated_ms)}</span></>} className="grow docpane">
        <div className="tools">
          {note.own && !editing && <Button onClick={() => setEditing(true)}>[e] Edit</Button>}
          {note.own && !editing && <Button variant="danger" onClick={() => setDeleting(true)}>Delete</Button>}
          <a className="docback" href={back}><Key k="esc" /> ← notes</a>
        </div>
        <ErrorLine error={error} />
        {editing
          ? <Editor note={note} close={() => { setEditing(false); reload(); }} />
          : <article className="doc-text">{note.body.trim() ? <Markdown text={note.body} /> : <Empty title="This note is empty." />}</article>}
      </Pane>
      <div className="col side">
        {note.own && <Sharing note={note} targets={data.targets} done={reload} />}
        <Pane name="task" title="task">
          {note.task_id
            ? <a className="vio doctask" href={href({ view: "task", id: note.task_id })}>Turned into a task →</a>
            : note.own
              ? <ToTask note={note} places={data.targets.filter((t) => t.kind !== "user")} done={() => reload().then(() => toast("Task created."))} />
              : <p className="muted">Not a task yet. Only its author turns it into one.</p>}
        </Pane>
      </div>
      {deleting && (
        <Modal title="delete note" onClose={() => setDeleting(false)} narrow>
          <p>Delete this note? It cannot be brought back.{note.task_id && " Its task stays."}</p>
          <ErrorLine error={act.error} />
          <div className="row wrap">
            <Button variant="danger" disabled={act.busy} onClick={() => act.run(() => co("DELETE", `/notes/${id}`), () => (location.hash = back))}>Delete</Button>
            <Button onClick={() => setDeleting(false)} autoFocus>Cancel</Button>
          </div>
        </Modal>
      )}
    </>
  );
}

function Editor({ note, close }: { note: Note; close: () => void }) {
  const [body, setBody] = useDraft(`note:${note.id}`, note.body);
  const act = useAction();
  const end = () => {
    setBody("");
    close();
  };
  const save = () => { if (!act.busy) act.run(() => co("PATCH", `/notes/${note.id}`, { body }), end); };
  useHotkeys([{ key: "esc", text: "cancel", status: true, run: end }]);
  return (
    <form className="stack" onSubmit={(e) => { e.preventDefault(); save(); }}
      onKeyDown={(e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
          e.preventDefault();
          save();
        }
      }}>
      <label>Text (Markdown)
        <textarea className="doc-ed" value={body} onChange={(e) => setBody(e.target.value)} autoFocus />
      </label>
      <ErrorLine error={act.error} />
      <div className="row wrap">
        <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
        <Button onClick={end}>Cancel</Button>
      </div>
    </form>
  );
}

const KINDS = [["department", "Departments"], ["project", "Projects"], ["user", "People"]] as const;

/// The targets as one select, grouped by kind; `pick` gets the chosen one.
function TargetSelect({ targets, label, first, value, disabled, pick }: { targets: Target[]; label: string; first: string; value: Target | null; disabled?: boolean; pick: (t: Target | null) => void }) {
  return (
    <select aria-label={label} disabled={disabled} value={value ? targets.indexOf(value) : ""} onChange={(e) => pick(targets[Number(e.target.value || -1)] ?? null)}>
      <option value="">{first}</option>
      {KINDS.map(([kind, text]) => targets.some((t) => t.kind === kind && !t.archived) && (
        <optgroup key={kind} label={text}>
          {targets.map((t, i) => t.kind === kind && !t.archived && <option key={t.id} value={i}>{t.name}</option>)}
        </optgroup>
      ))}
    </select>
  );
}

function Sharing({ note, targets, done }: { note: Note; targets: Target[]; done: () => unknown }) {
  const act = useAction();
  const set = (shares: Share[]) => act.run(() => co("PATCH", `/notes/${note.id}`, { shares }), done);
  const name = (s: Share) => targets.find((t) => t.kind === s.kind && t.id === s.id)?.name ?? `a ${s.kind === "user" ? "person" : s.kind}`;
  const open = targets.filter((t) => !note.shares.some((s) => s.kind === t.kind && s.id === t.id) && !(t.kind === "user" && t.id === note.author_id));
  return (
    <Pane name="sharing" title={`shared with ${note.shares.length}`}>
      {note.shares.length === 0 && <p className="muted">Only you see this note.</p>}
      <div className="row wrap">
        {note.shares.map((s) => (
          <span key={`${s.kind} ${s.id}`} className="tag">{name(s)}
            <button type="button" aria-label={`Stop sharing with ${name(s)}`} disabled={act.busy} onClick={() => set(note.shares.filter((x) => x !== s))}>×</button>
          </span>
        ))}
      </div>
      <TargetSelect targets={open} label="Share with" first="Share with…" value={null} disabled={act.busy}
        pick={(t) => { if (t) set([...note.shares, { kind: t.kind, id: t.id }]); }} />
      <ErrorLine error={act.error} />
      <p className="hint">The people of a department or project, or one person, can read it. Only you change it. Agents never see notes.</p>
    </Pane>
  );
}

function ToTask({ note, places, done }: { note: Note; places: Target[]; done: () => unknown }) {
  const [picked, setWhere] = useState<Target | null>(null);
  // The same place in the newest list: a reload builds new objects, and a place that is gone is not chosen.
  const where = places.find((t) => t.kind === picked?.kind && t.id === picked.id) ?? null;
  const act = useAction();
  const turn = () => act.run(() => co("POST", `/notes/${note.id}/task`, where ? { [`${where.kind}_id`]: where.id } : {}), done);
  return (
    <div className="stack">
      <TargetSelect targets={places} label="Task in" first="in your department" value={where} pick={setWhere} />
      <ErrorLine error={act.error} />
      <div><Button onClick={turn} disabled={act.busy || !note.body.trim()}>Turn into a task</Button></div>
      <p className="hint">The task gets this text as its description, so everyone who sees the task reads it, agents too. The note stays.</p>
    </div>
  );
}
