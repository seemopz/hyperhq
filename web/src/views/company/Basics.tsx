import { useEffect, useState } from "react";
import { co, type Department, type Goal, type Project } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { Button, Empty, ErrorLine, Field, Modal, useAction, useDraft, useShell } from "../common";
import { activeProjects, descendants, GOAL_STATES, goalTree, grantable, type CompanySettings, type Gate, type Member, type Secret } from "./model";
import { Grants } from "./Grants";
import { FormActions, SectionPane, useCursor } from "./parts";

/// The mission every agent reads at the start of a run; admins edit it with e.
export function Mission({ text, error, done }: { text: string; error: string | null; done: () => unknown }) {
  const admin = useShell().role === "admin";
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useDraft(`mission`);
  const act = useAction();
  const edit = () => {
    if (!draft) setDraft(text);
    setEditing(true);
  };
  const close = () => {
    setDraft("");
    setEditing(false);
  };
  useHotkeys(admin && !editing ? [{ key: "e", text: "edit mission", status: true, run: edit }] : []);
  return (
    <SectionPane title="mission" className="stack">
      <ErrorLine error={error ?? act.error} />
      {editing ? (
        <form className="stack" onSubmit={(e) => { e.preventDefault(); act.run(() => co("PUT", "/mission", { text: draft }), async () => { await done(); close(); }); }}>
          <textarea className="prose" rows={5} aria-label="Mission" value={draft} onChange={(e) => setDraft(e.target.value)} autoFocus />
          <FormActions busy={act.busy} save="Save mission" close={close} />
        </form>
      ) : (
        <div className="row wrap co-top">
          <p className="prose pre fill">{text || <span className="muted">No mission yet.</span>}</p>
          {admin && <Button onClick={edit} data-guide="mission-edit">[e] Edit</Button>}
        </div>
      )}
      <p className="muted">Every agent reads this at the start of each run.</p>
    </SectionPane>
  );
}

const GOAL_TONE: Record<string, string> = { active: "vio", achieved: "ok", dropped: "" };

/// Goals as a tree, filtered by status; admins change status and parent in place and add goals below.
export function Goals({ goals, error, done }: { goals: Goal[]; error: string | null; done: () => unknown }) {
  const admin = useShell().role === "admin";
  const [filter, setFilter] = useState("active");
  const [title, setTitle] = useDraft(`goal-new`);
  const [parent, setParent] = useState("");
  const act = useAction();
  const call = co;
  const name = new Map(goals.map((g) => [g.id, g.title]));
  const set = (g: Goal, patch: Partial<Goal>) => act.run(() => call("PATCH", `/goals/${g.id}`, patch), done);
  const count = (s: string) => goals.filter((g) => s === "all" || g.status === s).length;
  const rows = goalTree(goals, filter);
  return (
    <SectionPane title={`goals ${goals.length}`} className="flush">
      <div className="tools" role="group" aria-label="Show goals">
        <div className="segmented co-seg">
          {[...GOAL_STATES, "all"].map((s) => (
            <button key={s} type="button" aria-pressed={filter === s} onClick={() => setFilter(s)}>{s} <span className="muted">{count(s)}</span></button>
          ))}
        </div>
      </div>
      <ErrorLine error={error ?? act.error} />
      {rows.length === 0 && <Empty title={`No ${filter === "all" ? "" : `${filter} `}goals.`} />}
      {rows.map(({ goal: g, prefix }) => {
        const below = descendants(goals, g.id);
        return (
          <div key={g.id} className="co-line row wrap">
            <span className="fill">
              <span className="co-tree muted" aria-hidden="true">{prefix}</span>{g.title}
              {g.parent_goal_id && <span className="sr">, part of {name.get(g.parent_goal_id) ?? "another goal"}</span>}
            </span>
            {admin ? (
              <>
                <select aria-label={`Status of ${g.title}`} value={g.status} disabled={act.busy} onChange={(e) => set(g, { status: e.target.value })}>
                  {GOAL_STATES.map((s) => <option key={s}>{s}</option>)}
                </select>
                <label className="mini"><span className="muted">part of</span>
                  <select aria-label={`${g.title} is part of`} value={g.parent_goal_id ?? ""} disabled={act.busy} onChange={(e) => set(g, { parent_goal_id: e.target.value })}>
                    <option value="">— top level</option>
                    {goals.filter((o) => o.id !== g.id && !below.has(o.id)).map((o) => <option key={o.id} value={o.id}>{o.title}</option>)}
                  </select>
                </label>
              </>
            ) : <span className={`chip ${GOAL_TONE[g.status] ?? ""}`}>{g.status}</span>}
          </div>
        );
      })}
      {admin && (
        <form className="co-line row wrap" data-guide="goal-new" onSubmit={(e) => {
          e.preventDefault();
          act.run(() => call("POST", "/goals", { title: title.trim(), ...(parent ? { parent_goal_id: parent } : {}) }), async () => { await done(); setTitle(""); setParent(""); });
        }}>
          <input className="co-grow" aria-label="New goal" placeholder="New goal" value={title} onChange={(e) => setTitle(e.target.value)} required autoComplete="off" />
          <label className="mini"><span className="muted">part of</span>
            <select aria-label="New goal is part of" value={parent} onChange={(e) => setParent(e.target.value)}>
              <option value="">— top level</option>
              {goals.filter((g) => g.status === "active").map((g) => <option key={g.id} value={g.id}>{g.title}</option>)}
            </select>
          </label>
          <Button variant="primary" type="submit" disabled={act.busy || !title.trim()}>New goal</Button>
        </form>
      )}
    </SectionPane>
  );
}

/// Projects with a cursor (j/k); admins edit (e), change own settings (s) and create (n), each in a popup.
export function Projects(
  { projects, members, settings, error, done }:
  { projects: Project[]; members: Member[]; settings: CompanySettings | null; error: string | null; done: () => unknown },
) {
  const admin = useShell().role === "admin";
  const [archived, setArchived] = useState(false);
  const shown = archived ? projects : activeProjects(projects);
  const hidden = projects.length - activeProjects(projects).length;
  const cursor = useCursor(shown.map((p) => p.id), "project");
  const [edit, setEdit] = useState<Project | null>(null);
  const [own, setOwn] = useState<Project | null>(null);
  const [creating, setCreating] = useState(false);
  const cur = shown.find((p) => p.id === cursor.cur) ?? null;
  const overrides = (id: string) => settings?.projects.filter((o) => o.project_id === id) ?? [];
  useHotkeys([
    { key: "j/k", text: "select", status: true, run: (k) => cursor.move(k === "j" ? 1 : -1) },
    ...(admin ? [
      { key: "e", text: "edit", status: true, run: () => cur && setEdit(cur) },
      ...(settings ? [{ key: "s", text: "settings", status: true, run: () => cur && setOwn(cur) }] : []),
      { key: "n", text: "new project", status: true, run: () => setCreating(true) },
    ] : []),
  ]);
  return (
    <SectionPane title={`projects ${shown.length}`} className="flush">
      <div className="tools">
        {admin ? <Button variant="primary" onClick={() => setCreating(true)}>[n] New project</Button> : <span className="muted">Only company admins change projects.</span>}
        {hidden > 0 && <label className="inline"><input type="checkbox" checked={archived} onChange={(e) => setArchived(e.target.checked)} /> Show archived ({hidden})</label>}
        <span className="fhint">{admin ? "j/k select · e edit · s settings" : "j/k select"}</span>
      </div>
      <ErrorLine error={error} />
      {projects.length === 0 && <Empty title="No projects yet." hint={admin ? "Press n to add one." : undefined} />}
      {shown.map((p) => {
        const n = overrides(p.id).length;
        return (
          <div key={p.id} className="co-line co-row stack gap2" {...cursor.row(p.id)}>
            <div className="row wrap">
              <span className="vio">{p.name}</span>
              {p.archived_ms != null && <span className="chip">archived</span>}
              <span className="muted fill break">{p.repo_url || p.folder || "no repository or folder"}</span>
              {admin && (
                <span className="row co-acts">
                  <Button size="sm" onClick={() => setEdit(p)} aria-label={`Edit ${p.name}`}>Edit</Button>
                  {settings && <Button size="sm" onClick={() => setOwn(p)} aria-label={`Settings of ${p.name}`}>Settings</Button>}
                </span>
              )}
            </div>
            {p.description && <p className="prose co-small dim">{p.description}</p>}
            {(p.connectors.length > 0 || n > 0) && (
              <div className="row wrap muted co-meta">
                {p.connectors.length > 0 && <span>connectors {p.connectors.map((c) => <span key={c} className="chip">{c}</span>)}</span>}
                {n > 0 && <span>{n} own setting{n === 1 ? "" : "s"}</span>}
              </div>
            )}
          </div>
        );
      })}
      {creating && <NewProject close={() => setCreating(false)} done={done} />}
      {edit && <ProjectEdit project={edit} members={members} close={() => setEdit(null)} done={done} />}
      {own && settings && <ProjectSettings project={own} company={settings.company} overrides={overrides(own.id)} close={() => setOwn(null)} done={done} />}
    </SectionPane>
  );
}

function NewProject({ close, done }: { close: () => void; done: () => unknown }) {
  const [name, setName] = useDraft(`project-new`);
  const act = useAction();
  return (
    <Modal title="new project" onClose={close} narrow>
      <form className="stack" onSubmit={(e) => { e.preventDefault(); act.run(() => co("POST", "/projects", { name: name.trim() }), async () => { await done(); setName(""); close(); }); }}>
        <Field label="Name"><input value={name} onChange={(e) => setName(e.target.value)} required autoComplete="off" autoFocus /></Field>
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save="Create" close={close} />
      </form>
    </Modal>
  );
}

const RIGHTS = ["read", "write", "manage"];

/// Remotes the worker hands a GitHub token to (as `domain::is_github_https`).
const isGithubHttps = (url: string | null | undefined) => !!url?.startsWith("https://github.com/");

/// Name, description, repository or folder, connectors, and per-project rights (spec §14). Rights save on change.
function ProjectEdit({ project, members, close, done }: { project: Project; members: Member[]; close: () => void; done: () => unknown }) {
  const [f, setF] = useState(project);
  const [rights, setRights] = useState<{ user_id: string; right: string }[] | null>(null);
  const [library, setLibrary] = useState<string[]>([]);
  const [departments, setDepartments] = useState<Department[]>([]);
  const [secrets, setSecrets] = useState<string[]>([]);
  const admin = useShell().role === "admin";
  const act = useAction();
  const call = co;
  const loadRights = () => (call("GET", `/projects/${project.id}/rights`) as Promise<{ user_id: string; right: string }[]>).then(setRights);
  // Mounted when the popup opens: rights and the connector library load once per opening.
  useEffect(() => {
    act.run(loadRights);
    (call("GET", "/connectors") as Promise<{ name: string }[]>).then((l) => setLibrary(l.map((x) => x.name))).catch(() => setLibrary([]));
    (call("GET", "/departments") as Promise<Department[]>).then(setDepartments).catch(() => setDepartments([]));
    // Only an admin can pick the repository's secret (and list secrets).
    if (admin)
      Promise.all([call("GET", "/secrets") as Promise<Secret[]>, (call("GET", "/gates") as Promise<Gate[]>).catch(() => [] as Gate[])])
        .then(([s, g]) => setSecrets(s.map((x) => x.name).filter((n) => grantable(n, g))))
        .catch(() => setSecrets([]));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const github = isGithubHttps(f.repo_url);
  const changed = (k: keyof Project) => (f[k] ?? "") !== (project[k] ?? "");
  const save = () => {
    const patch: Record<string, unknown> = {};
    for (const k of ["name", "description", "repo_url", "repo_secret", "folder", "department_id"] as const) if (changed(k)) patch[k] = f[k] ?? "";
    // A secret only serves a GitHub repository: moving elsewhere drops it.
    if (f.repo_secret && !github) patch.repo_secret = "";
    if (f.connectors.join() !== project.connectors.join()) patch.connectors = f.connectors;
    act.run(() => call("PATCH", `/projects/${project.id}`, patch), async () => { await done(); close(); });
  };
  const setRight = (user: string, right: string) =>
    act.run(
      () => (right ? call("PUT", `/projects/${project.id}/rights/${encodeURIComponent(user)}`, { right }) : call("DELETE", `/projects/${project.id}/rights/${encodeURIComponent(user)}`)),
      loadRights,
    );
  const own = new Map(rights?.map((r) => [r.user_id, r.right]));
  return (
    <Modal title={`edit ${project.name}`} onClose={close}>
      <form className="grid2" onSubmit={(e) => { e.preventDefault(); save(); }}>
        <Field label="Name"><input value={f.name} onChange={(e) => setF({ ...f, name: e.target.value })} required autoComplete="off" /></Field>
        <Field label="Description"><textarea className="prose" rows={2} value={f.description} onChange={(e) => setF({ ...f, description: e.target.value })} /></Field>
        <Field label="Repository" hint="git URL; each task gets its own clone"><input value={f.repo_url ?? ""} onChange={(e) => setF({ ...f, repo_url: e.target.value })} autoComplete="off" /></Field>
        {admin && github && (
          <Field label="Repository token" hint="opens a private repository for HyperHQ's clone; read access is enough">
            <select value={f.repo_secret ?? ""} onChange={(e) => setF({ ...f, repo_secret: e.target.value || null })}>
              <option value="">company GitHub token (GITHUB_TOKEN_NO_MERGE, else GITHUB_TOKEN)</option>
              {[...new Set([...secrets, ...(f.repo_secret ? [f.repo_secret] : [])])].map((n) => <option key={n} value={n}>{n}</option>)}
            </select>
          </Field>
        )}
        <Field label="Folder on the server" hint="linked into each task"><input value={f.folder ?? ""} onChange={(e) => setF({ ...f, folder: e.target.value })} autoComplete="off" /></Field>
        {admin && departments.length > 1 && (
          <Field label="Department" hint="moving the project takes its open tasks along">
            <select value={f.department_id} onChange={(e) => setF({ ...f, department_id: e.target.value })}>
              {departments.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
            </select>
          </Field>
        )}
        <div className="full stack gap2" role="group" aria-labelledby="pe-conns">
          <span id="pe-conns" className="muted">Connectors for every run in this project (besides the agent's own)</span>
          {library.length ? (
            <div className="row wrap">
              {library.map((n) => (
                <label key={n} className="inline">
                  <input type="checkbox" checked={f.connectors.includes(n)}
                    onChange={(e) => setF({ ...f, connectors: e.target.checked ? [...f.connectors, n] : f.connectors.filter((x) => x !== n) })} /> {n}
                </label>
              ))}
            </div>
          ) : <span className="hint">The company has no connectors yet.</span>}
        </div>
        <div className="full"><ErrorLine error={act.error} /></div>
        <FormActions busy={act.busy} save="Save" close={close} />
      </form>
      <div className="stack gap2 co-rights">
        <h3>Rights in this project</h3>
        <p className="muted">{members.length ? "Without an entry the company role applies. A change saves at once." : "The company has no members yet."}</p>
        {members.map((m) => (
          <div key={m.user_id} className="row wrap co-line">
            <span className="fill">{m.name} <span className="muted">{m.role}</span></span>
            <select aria-label={`Right of ${m.name} in ${project.name}`} value={own.get(m.user_id) ?? ""} disabled={act.busy || rights === null}
              onChange={(e) => setRight(m.user_id, e.target.value)}>
              <option value="">company role</option>
              {RIGHTS.map((r) => <option key={r}>{r}</option>)}
            </select>
          </div>
        ))}
      </div>
      <div className="stack gap2 co-rights">
        <h3>Connectors of this project</h3>
        <Grants scope="project" id={project.id} />
      </div>
      {admin && <RemoveProject project={project} close={close} done={done} />}
    </Modal>
  );
}

/// Archive (can be undone) or delete, keeping the contents or not. Both deletes ask for the name.
function RemoveProject({ project, close, done }: { project: Project; close: () => void; done: () => unknown }) {
  const [contents, setContents] = useState<"keep" | "delete" | null>(null);
  const [name, setName] = useState("");
  const act = useAction();
  const archived = project.archived_ms != null;
  const finish = async () => { await done(); close(); };
  const pick = (c: "keep" | "delete") => { setContents(c); setName(""); };
  return (
    <div className="stack gap2 co-rights">
      <h3>Remove project</h3>
      <div className="row wrap">
        <span className="fill muted">{archived ? "Brings the project back. Its routines stay paused." : "Hides the project and pauses its routines. Can be undone."}</span>
        <Button disabled={act.busy} onClick={() => act.run(() => co(archived ? "DELETE" : "POST", `/projects/${project.id}/archive`), finish)}>
          {archived ? "Unarchive" : "Archive"}
        </Button>
      </div>
      <div className="row wrap">
        <span className="fill muted">
          Tasks and documents stay without a project and may become visible to more people. Routines are paused.
          {project.repo_url && " Old working copies lose git."}
        </span>
        <Button disabled={act.busy} onClick={() => pick("keep")}>Delete, keep contents</Button>
      </div>
      <div className="row wrap">
        <span className="fill muted">Removes its tasks, documents, routines, run protocols, queued runs, task files and attachments. Cost figures stay. Cannot be undone.</span>
        <Button variant="danger" disabled={act.busy} onClick={() => pick("delete")}>Delete everything</Button>
      </div>
      {contents && (
        <form className="stack gap2" onSubmit={(e) => { e.preventDefault(); if (name === project.name) act.run(() => co("DELETE", `/projects/${project.id}?contents=${contents}`), finish); }}>
          <Field label="Type the project name to confirm" hint={contents === "keep" ? "The project goes; its contents stay." : "The project and everything in it goes."}>
            <input value={name} onChange={(e) => setName(e.target.value)} autoComplete="off" autoFocus />
          </Field>
          <div className="row wrap">
            <Button variant="danger" type="submit" disabled={act.busy || name !== project.name}>
              {contents === "keep" ? `Delete ${project.name}` : `Delete ${project.name} and everything`}
            </Button>
            <Button onClick={() => setContents(null)}>Cancel</Button>
          </div>
        </form>
      )}
      <ErrorLine error={act.error} />
    </div>
  );
}

// Not `board`: it only hides the company's board view, which has no per-project form.
const OVERRIDABLE = ["review_before_delivery", "review_after_completion", "plan_approval", "review_gate", "subtask_notices", "documents"];
// Values other than on and off.
const VALUES: Record<string, string[]> = { review_gate: ["none", "human"], subtask_notices: ["all", "lead"] };
const HINTS: Record<string, string> = { subtask_notices: "lead: the coordinating agent looks into failing or unfinished sub-tasks, and people get its summary. Decisions are always sent." };

const GIT_KEYS: [string, string][] = [["git_author_name", "name"], ["git_author_email", "e-mail"]];

/// A text setting of a project: empty follows the company (shown as the placeholder); saved on leaving the field or Enter.
function TextOverride(
  { label, value, company, busy, save }:
  { label: string; value: string; company: string; busy: boolean; save: (v: string) => unknown },
) {
  const [text, setText] = useState(value);
  useEffect(() => setText(value), [value]);
  const commit = () => { if (text.trim() !== value) save(text.trim()); };
  return (
    <Field label={label}>
      <input value={text} placeholder={`company: ${company}`} disabled={busy} autoComplete="off" spellCheck={false}
        onChange={(e) => setText(e.target.value)} onBlur={commit}
        onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); commit(); } }} />
    </Field>
  );
}

/// A project may differ from the company in these settings; "company" removes the override. Saves on change.
function ProjectSettings(
  { project, company, overrides, close, done }:
  { project: Project; company: Record<string, string>; overrides: { key: string; value: string }[]; close: () => void; done: () => unknown },
) {
  const act = useAction();
  const call = co;
  const own = new Map(overrides.map((o) => [o.key, o.value]));
  const set = (key: string, value: string) =>
    act.run(() => (value === "" ? call("DELETE", `/projects/${project.id}/settings/${key}`) : call("PUT", `/settings/${key}`, { value, project_id: project.id })), done);
  return (
    <Modal title={`settings of ${project.name}`} onClose={close} narrow>
      <div className="stack">
        <p className="muted">Each setting follows the company unless the project sets its own. A change saves at once.</p>
        <ErrorLine error={act.error} />
        <div className="stack gap2 co-line">
          <span>git author <span className="hint">Who agents' commits on this project's tasks are by; {"{agent}"} becomes the agent's name. Empty: the company's. Saves when you leave the field.</span></span>
          <div className="grid2">
            {GIT_KEYS.map(([key, text]) => (
              <TextOverride key={key} label={text} value={own.get(key) ?? ""} company={company[key] ?? ""} busy={act.busy} save={(v) => set(key, v)} />
            ))}
          </div>
        </div>
        {OVERRIDABLE.map((key) => (
          <label key={key} className="row wrap co-line">
            <span className="fill">{key.replace(/_/g, " ")}{HINTS[key] && <span className="hint">{HINTS[key]}</span>}</span>
            <select value={own.get(key) ?? ""} disabled={act.busy} onChange={(e) => set(key, e.target.value)}>
              <option value="">company ({company[key]})</option>
              {(VALUES[key] ?? ["on", "off"]).map((v) => <option key={v} value={v}>{v}</option>)}
              {key === "review_gate" && own.get(key)?.startsWith("agent:") && <option value={own.get(key)}>{own.get(key)}</option>}
            </select>
          </label>
        ))}
        <div><Button onClick={close}>Close</Button></div>
      </div>
    </Modal>
  );
}
