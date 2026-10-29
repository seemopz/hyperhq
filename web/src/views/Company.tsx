import { useState } from "react";
import { api, co, type Goal, type Project } from "../api";
import { usePoll } from "../poll";
import { ErrorLine, useAction, when } from "./common";

interface Member { user_id: string; name: string; role: string; reports_to: string | null }
interface InstanceUser { id: string; email: string; name: string; instance_admin: boolean; disabled: boolean; directory: boolean }
interface Secret { name: string; updated_ms: number; updated_by: string }
interface Key { id: string; name: string; scopes: string[]; created_ms: number; last_used_ms: number | null; revoked_ms: number | null }

/// Mission, goals, projects, members, secrets and service keys. Sections the caller may not see
/// show the API's "not allowed" instead of disappearing.
export function CompanyView({ slug }: { slug: string }) {
  const call = co(slug);
  const settle = <T,>(p: Promise<T>) => p.then((v) => ({ ok: v as T, err: null as string | null })).catch((e) => ({ ok: null as T | null, err: String(e.message ?? e) }));
  const { data, reload } = usePoll(
    async () => {
      const [mission, goals, projects, members, secrets, keys, settings, agents] = await Promise.all([
        settle(call("GET", "/mission") as Promise<{ text: string | null }>),
        settle(call("GET", "/goals") as Promise<Goal[]>),
        settle(call("GET", "/projects") as Promise<Project[]>),
        settle(call("GET", "/members") as Promise<Member[]>),
        settle(call("GET", "/secrets") as Promise<Secret[]>),
        settle(call("GET", "/service-keys") as Promise<Key[]>),
        settle(call("GET", "/settings") as Promise<{ company: Record<string, string>; projects: { key: string; project_id: string; value: string }[] }>),
        settle(call("GET", "/agents") as Promise<{ name: string; owner_user_id: string | null }[]>),
      ]);
      const users = await api<InstanceUser[]>("GET", "/api/users").catch(() => null);
      const me = await api<{ user: { id: string } }>("GET", "/auth/me").then((r) => r.user.id).catch(() => "");
      return { mission, goals, projects, members, secrets, keys, settings, agents, users, me };
    },
    0,
    [slug],
  );
  if (!data) return null;
  return (
    <section>
      <h2>Company</h2>
      <nav className="chips" aria-label="Company sections">
        {SECTIONS.map((name) => <button key={name} className="chip" onClick={() => jump(name)}>{name}</button>)}
      </nav>
      <Mission slug={slug} text={data.mission.ok?.text ?? ""} error={data.mission.err} done={reload} />
      <h3>Goals</h3>
      <ErrorLine error={data.goals.err} />
      <ul>{data.goals.ok?.map((g) => <GoalItem key={g.id} slug={slug} goal={g} goals={data.goals.ok ?? []} done={reload} />)}</ul>
      <SimpleCreate label="New goal" field="title" onCreate={(title) => call("POST", "/goals", { title })} done={reload} />
      <h3>Projects</h3>
      <ErrorLine error={data.projects.err} />
      <ul>
        {data.projects.ok?.map((p) => (
          <li key={p.id}>
            {p.name} <span className="muted small">{p.repo_url ?? p.folder ?? ""}</span>
            <ProjectEdit slug={slug} project={p} members={data.members.ok ?? []} done={reload} />
            {data.settings.ok && (
              <ProjectSettings
                slug={slug}
                project={p.id}
                company={data.settings.ok.company}
                overrides={data.settings.ok.projects.filter((o) => o.project_id === p.id)}
                done={reload}
              />
            )}
          </li>
        ))}
      </ul>
      <SimpleCreate label="New project" field="name" onCreate={(name) => call("POST", "/projects", { name })} done={reload} />
      <h3>Members</h3>
      <ErrorLine error={data.members.err} />
      <Members slug={slug} members={data.members.ok ?? []} users={data.users} me={data.me} done={reload} />
      <Settings
        slug={slug}
        values={data.settings.ok?.company ?? null}
        error={data.settings.err}
        agents={(data.agents.ok ?? []).filter((a) => !a.owner_user_id)}
        done={reload}
      />
      <Routines slug={slug} projects={data.projects.ok ?? []} />
      <Templates slug={slug} done={reload} />
      <Connectors slug={slug} />
      <Gates slug={slug} />
      <NextcloudMirror slug={slug} projects={data.projects.ok ?? []} />
      <Secrets slug={slug} list={data.secrets.ok} error={data.secrets.err} done={reload} />
      <Keys slug={slug} list={data.keys.ok} error={data.keys.err} done={reload} />
      <AuditLog slug={slug} members={data.members.ok ?? []} />
    </section>
  );
}

// The page's h3 headings in order; several sections load on their own, so they are found by text on click.
const SECTIONS = ["Mission", "Goals", "Projects", "Members", "Settings", "Routines", "Agent templates", "Connectors", "Approval gates", "Nextcloud Deck mirror", "Secrets", "Service keys", "Audit log"];

function jump(name: string) {
  [...document.querySelectorAll(".page h3")].find((h) => h.textContent === name)?.scrollIntoView({ behavior: "smooth" });
}

const ROLES = ["viewer", "member", "admin"];

/// A goal's status and its parent goal (spec §4: mission → goals → tasks).
function GoalItem({ slug, goal, goals, done }: { slug: string; goal: Goal; goals: Goal[]; done: () => void }) {
  const act = useAction();
  const set = (patch: Partial<Goal>) => act.run(() => co(slug)("PATCH", `/goals/${goal.id}`, patch), done);
  return (
    <li className="row wrap">
      <span>{goal.title}</span>
      <select aria-label={`Status of ${goal.title}`} value={goal.status} onChange={(e) => set({ status: e.target.value })}>
        {["active", "achieved", "dropped"].map((s) => <option key={s}>{s}</option>)}
      </select>
      <label className="inline small">part of
        <select value={goal.parent_goal_id ?? ""} onChange={(e) => set({ parent_goal_id: e.target.value })}>
          <option value="">nothing</option>
          {goals.filter((g) => g.id !== goal.id).map((g) => <option key={g.id} value={g.id}>{g.title}</option>)}
        </select>
      </label>
      <ErrorLine error={act.error} />
    </li>
  );
}

const RIGHTS = ["read", "write", "manage"];

/// Name, description, repository or folder (company admins only), and per-project rights (spec §14).
function ProjectEdit({ slug, project, members, done }: { slug: string; project: Project; members: Member[]; done: () => void }) {
  const [open, setOpen] = useState(false);
  const [f, setF] = useState(project);
  const [rights, setRights] = useState<{ user_id: string; right: string }[] | null>(null);
  const [library, setLibrary] = useState<string[]>([]);
  const act = useAction();
  const call = co(slug);
  const loadRights = () => (call("GET", `/projects/${project.id}/rights`) as Promise<{ user_id: string; right: string }[]>).then(setRights);
  const toggle = () => {
    if (!open) {
      setF(project);
      act.run(loadRights, () => {});
      (call("GET", "/connectors") as Promise<{ name: string }[]>).then((l) => setLibrary(l.map((x) => x.name))).catch(() => setLibrary([]));
    }
    setOpen(!open);
  };
  const changed = (k: keyof Project) => (f[k] ?? "") !== (project[k] ?? "");
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    const patch: Record<string, unknown> = {};
    for (const k of ["name", "description", "repo_url", "folder"] as const) if (changed(k)) patch[k] = f[k] ?? "";
    if (f.connectors.join() !== project.connectors.join()) patch.connectors = f.connectors;
    act.run(() => call("PATCH", `/projects/${project.id}`, patch), () => { setOpen(false); done(); });
  };
  const setRight = (user: string, right: string) =>
    act.run(
      () => (right ? call("PUT", `/projects/${project.id}/rights/${encodeURIComponent(user)}`, { right }) : call("DELETE", `/projects/${project.id}/rights/${encodeURIComponent(user)}`)),
      loadRights,
    );
  const own = new Map(rights?.map((r) => [r.user_id, r.right]));
  return (
    <>
      {" "}
      <button className="link small" onClick={toggle} aria-expanded={open}>edit</button>
      {open && (
        <div className="card form small">
          <form className="form" onSubmit={save}>
            <label>Name<input value={f.name} onChange={(e) => setF({ ...f, name: e.target.value })} required /></label>
            <label>Description<textarea rows={2} value={f.description} onChange={(e) => setF({ ...f, description: e.target.value })} /></label>
            <label>Repository (git URL; each task gets its own clone)<input value={f.repo_url ?? ""} onChange={(e) => setF({ ...f, repo_url: e.target.value })} /></label>
            <label>Folder on the server (linked into each task)<input value={f.folder ?? ""} onChange={(e) => setF({ ...f, folder: e.target.value })} /></label>
            {library.length > 0 && (
              <fieldset>
                <legend>Connectors for every run in this project (besides the agent's own)</legend>
                {library.map((n) => (
                  <label key={n} className="inline">
                    <input type="checkbox" checked={f.connectors.includes(n)}
                      onChange={(e) => setF({ ...f, connectors: e.target.checked ? [...f.connectors, n] : f.connectors.filter((x) => x !== n) })} /> {n}
                  </label>
                ))}
              </fieldset>
            )}
            <div className="row">
              <button type="submit" disabled={act.busy}>Save</button>
              <button type="button" className="link" onClick={() => setOpen(false)}>Cancel</button>
            </div>
          </form>
          <ErrorLine error={act.error} />
          <h4>Rights in this project</h4>
          <p className="muted">{members.length ? "Without an entry the company role applies." : "The company has no members yet."}</p>
          <ul className="members">
            {members.map((m) => (
              <li key={m.user_id} className="row wrap">
                <span>{m.name} <span className="muted">({m.role})</span></span>
                <select aria-label={`Right of ${m.name} in ${project.name}`} value={own.get(m.user_id) ?? ""} disabled={act.busy || rights === null}
                  onChange={(e) => setRight(m.user_id, e.target.value)}>
                  <option value="">company role</option>
                  {RIGHTS.map((r) => <option key={r}>{r}</option>)}
                </select>
              </li>
            ))}
          </ul>
        </div>
      )}
    </>
  );
}

interface Routine {
  id: string;
  name: string;
  cron: string | null;
  task_title: string;
  task_description: string;
  assignee_agent_id: string | null;
  project_id: string | null;
  overlap: string;
  webhook: boolean;
  enabled: boolean;
  next_fire_ms: number | null;
  last_fired_ms: number | null;
}

/// Recurring work (spec §6.6): each firing creates a task; cron, by hand or by webhook. Company admins.
function Routines({ slug, projects }: { slug: string; projects: Project[] }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(
    async () => {
      const [routines, agents] = await Promise.all([
        call("GET", "/routines") as Promise<Routine[]>,
        call("GET", "/agents") as Promise<{ id: string; name: string }[]>,
      ]);
      return { routines, agents };
    },
    0,
    [slug],
  );
  const [editing, setEditing] = useState<string | null>(null);
  const [hook, setHook] = useState<{ id: string; url: string; token: string; header: string } | null>(null);
  const act = useAction();
  const names = new Map(data?.agents.map((a) => [a.id, a.name]));
  const webhook = (r: Routine, on: boolean) =>
    act.run(async () => {
      const v = (await call(on ? "POST" : "DELETE", `/routines/${r.id}/webhook`)) as { url_path: string; token: string; header: string } | null;
      setHook(on && v ? { id: r.id, url: location.origin + v.url_path, token: v.token, header: v.header } : null);
    }, reload);
  return (
    <>
      <h3>Routines</h3>
      <ErrorLine error={error ?? act.error} />
      <ul className="members">
        {data?.routines.map((r) => (
          <li key={r.id}>
            <div className="row wrap">
              <strong>{r.name}</strong>
              <span className="muted small">
                {r.cron ?? "by hand"} → {r.task_title}{r.assignee_agent_id ? ` @${names.get(r.assignee_agent_id) ?? "agent"}` : ""} · {r.overlap}
                {r.enabled && r.next_fire_ms ? ` · next ${when(r.next_fire_ms)}` : ""}
                {r.last_fired_ms ? ` · last ${when(r.last_fired_ms)}` : ""}
              </span>
              <label className="inline small">
                <input type="checkbox" checked={r.enabled} disabled={act.busy}
                  onChange={(e) => act.run(() => call("PATCH", `/routines/${r.id}`, { enabled: e.target.checked }), reload)} /> enabled
              </label>
              <button className="link" disabled={act.busy} onClick={() => act.run(() => call("POST", `/routines/${r.id}/fire`), reload)}>run now</button>
              <button className="link" onClick={() => setEditing(editing === r.id ? null : r.id)}>edit</button>
              <button className="link" disabled={act.busy} onClick={() => webhook(r, !r.webhook)}>{r.webhook ? "remove webhook" : "add webhook"}</button>
              <button className="link" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/routines/${r.id}`), reload)}>delete</button>
            </div>
            {hook?.id === r.id && (
              <p className="card small">
                POST to <code>{hook.url}</code> with the header <code>{hook.header}: {hook.token}</code>. The token is shown only now.
              </p>
            )}
            {editing === r.id && (
              <RoutineForm slug={slug} routine={r} agents={data.agents} projects={projects} done={() => { setEditing(null); reload(); }} />
            )}
          </li>
        ))}
      </ul>
      {editing === "new" ? (
        <RoutineForm slug={slug} agents={data?.agents ?? []} projects={projects} done={() => { setEditing(null); reload(); }} />
      ) : (
        <button className="link" onClick={() => setEditing("new")}>New routine</button>
      )}
    </>
  );
}

function RoutineForm(
  { slug, routine, agents, projects, done }:
  { slug: string; routine?: Routine; agents: { id: string; name: string }[]; projects: Project[]; done: () => void },
) {
  const [f, setF] = useState({
    name: routine?.name ?? "",
    cron: routine?.cron ?? "",
    task_title: routine?.task_title ?? "",
    task_description: routine?.task_description ?? "",
    assignee_agent_id: routine?.assignee_agent_id ?? "",
    project_id: routine?.project_id ?? "",
    overlap: routine?.overlap ?? "skip",
  });
  const act = useAction();
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(() => (routine ? co(slug)("PATCH", `/routines/${routine.id}`, f) : co(slug)("POST", "/routines", { ...f, enabled: false })), done);
  };
  return (
    <form className="card form" onSubmit={submit}>
      <label>Name<input value={f.name} onChange={(e) => setF({ ...f, name: e.target.value })} required /></label>
      <label>Cron (minute hour day month weekday, server time; empty = only by hand or webhook)
        <input value={f.cron} onChange={(e) => setF({ ...f, cron: e.target.value })} placeholder="0 7 * * 1-5" />
      </label>
      <label>Task title<input value={f.task_title} onChange={(e) => setF({ ...f, task_title: e.target.value })} required /></label>
      <label>Task description<textarea rows={3} value={f.task_description} onChange={(e) => setF({ ...f, task_description: e.target.value })} /></label>
      <div className="row wrap">
        <label>Agent
          <select value={f.assignee_agent_id} onChange={(e) => setF({ ...f, assignee_agent_id: e.target.value })}>
            <option value="">nobody</option>
            {agents.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
          </select>
        </label>
        <label>Project
          <select value={f.project_id} onChange={(e) => setF({ ...f, project_id: e.target.value })}>
            <option value="">none</option>
            {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        </label>
        <label>While the last task is open
          <select value={f.overlap} onChange={(e) => setF({ ...f, overlap: e.target.value })}>
            <option value="skip">skip</option>
            <option value="queue">queue one more</option>
            <option value="parallel">start another</option>
          </select>
        </label>
      </div>
      <ErrorLine error={act.error} />
      <div className="row">
        <button type="submit" disabled={act.busy}>{routine ? "Save" : "Create (disabled until you enable it)"}</button>
        <button type="button" className="link" onClick={done}>Cancel</button>
      </div>
    </form>
  );
}

interface AuditEntry { seq: number; ts_ms: number; actor_kind: string; actor_id: string; action: string; target: string; detail: unknown }

/// The append-only audit log (spec §14), newest first, 200 at a time. Company admins only.
function AuditLog({ slug, members }: { slug: string; members: Member[] }) {
  const [entries, setEntries] = useState<AuditEntry[] | null>(null);
  const [more, setMore] = useState(true);
  const act = useAction();
  const names = new Map(members.map((m) => [m.user_id, m.name]));
  const load = () => {
    const before = entries?.length ? entries[entries.length - 1].seq : Number.MAX_SAFE_INTEGER;
    return act.run(
      async () => {
        const page = (await co(slug)("GET", `/audit?before=${before}`)) as AuditEntry[];
        setEntries([...(entries ?? []), ...page]);
        setMore(page.length === 200);
      },
      () => {},
    );
  };
  return (
    <>
      <h3>Audit log</h3>
      <ErrorLine error={act.error} />
      {entries === null ? <button className="link" onClick={load}>Show the audit log</button> : (
        <>
          <table className="table small">
            <thead><tr><th scope="col">When</th><th scope="col">Who</th><th scope="col">What</th><th scope="col">Detail</th></tr></thead>
            <tbody>
              {entries.map((e) => (
                <tr key={e.seq}>
                  <td>{when(e.ts_ms)}</td>
                  <td>{names.get(e.actor_id) ?? `${e.actor_kind === "human" ? "person" : e.actor_kind} …${e.actor_id.slice(-6)}`}</td>
                  <td>{e.action}</td>
                  <td className="pre">{JSON.stringify(e.detail)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {more && <button className="link" disabled={act.busy} onClick={load}>older entries</button>}
        </>
      )}
    </>
  );
}

const SWITCHES: [string, string][] = [
  ["review_before_delivery", "Agents' tasks for people wait for the team lead's approval"],
  ["review_after_completion", "The agent that asked for a task checks it when a person finishes it"],
  ["plan_approval", "Manager agents propose plans of sub-tasks for approval"],
  ["documents", "Documents"],
  ["board", "Board"],
  ["personal_agents", "People may create personal agents from approved templates"],
];

// Not `board`: it only hides the company's board view, which has no per-project form.
const OVERRIDABLE = ["review_before_delivery", "review_after_completion", "plan_approval", "review_gate", "documents"];

/// A project may differ from the company in these settings; "company" removes the override.
function ProjectSettings(
  { slug, project, company, overrides, done }:
  { slug: string; project: string; company: Record<string, string>; overrides: { key: string; value: string }[]; done: () => void },
) {
  const [open, setOpen] = useState(false);
  const act = useAction();
  const call = co(slug);
  const own = new Map(overrides.map((o) => [o.key, o.value]));
  const set = (key: string, value: string) =>
    act.run(
      () => (value === "" ? call("DELETE", `/projects/${project}/settings/${key}`) : call("PUT", `/settings/${key}`, { value, project_id: project })),
      done,
    );
  return (
    <>
      {" "}
      <button className="link small" onClick={() => setOpen(!open)} aria-expanded={open}>
        settings{own.size > 0 ? ` (${own.size} own)` : ""}
      </button>
      {open && (
        <div className="form card small">
          <ErrorLine error={act.error} />
          {OVERRIDABLE.map((key) => (
            <label key={key} className="inline">
              {key.replace(/_/g, " ")}
              <select value={own.get(key) ?? ""} disabled={act.busy} onChange={(e) => set(key, e.target.value)}>
                <option value="">company ({company[key]})</option>
                {key === "review_gate"
                  ? ["none", "human"].map((v) => <option key={v} value={v}>{v}</option>)
                  : ["on", "off"].map((v) => <option key={v} value={v}>{v}</option>)}
                {key === "review_gate" && own.get(key)?.startsWith("agent:") && <option value={own.get(key)}>{own.get(key)}</option>}
              </select>
            </label>
          ))}
        </div>
      )}
    </>
  );
}

function Limit({ label, value, save }: { label: string; value: string; save: (v: string) => void }) {
  const [v, setV] = useState<string | null>(null);
  return (
    <form className="row" onSubmit={(e) => { e.preventDefault(); if (v !== null) save(v); }}>
      <label>{label}<input inputMode="numeric" value={v ?? value} onChange={(e) => setV(e.target.value)} size={10} /></label>
      <button type="submit" disabled={v === null || v === value}>Save</button>
    </form>
  );
}

const CONNECTOR = `{
  "name": "github",
  "kind": "stdio",
  "command": "/usr/local/bin/github-mcp-server",
  "args": ["stdio"],
  "env": { "GITHUB_PERSONAL_ACCESS_TOKEN": "secret:GITHUB_TOKEN" }
}`;

/// MCP servers agents may use (spec §9). Values written as secret:NAME come from the secrets below.
function Connectors({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(() => call("GET", "/connectors") as Promise<Record<string, unknown>[]>, 0, [slug]);
  const [text, setText] = useState<string | null>(null);
  // The connector being edited; saving under another name in use would replace that one.
  const [from, setFrom] = useState<string | null>(null);
  const act = useAction();
  const edit = (t: string | null, name: string | null) => { setText(t); setFrom(name); };
  const save = () =>
    act.run(async () => {
      const k = JSON.parse(text ?? "");
      // A new name must be free: the server refuses to replace a connector the page did not open.
      await call("PUT", `/connectors/${encodeURIComponent(String(k.name))}${k.name === from ? "" : "?create=true"}`, k);
    }, () => { edit(null, null); return reload(); });
  return (
    <>
      <h3>Connectors</h3>
      <p className="muted small">Agents list the ones they use under <code>connectors:</code> in their AGENT.md.</p>
      <ErrorLine error={error ?? act.error} />
      <ul className="list">
        {data?.map((k) => (
          <li key={String(k.name)} className="row wrap">
            <strong>{String(k.name)}</strong> <span className="muted small">{String(k.kind)} {String(k.command ?? k.url ?? "")}</span>
            <span className="spacer" />
            {"env" in k && <button className="link" onClick={() => edit(JSON.stringify(k, null, 2), String(k.name))}>Edit</button>}
            {"env" in k && <button className="link" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/connectors/${encodeURIComponent(String(k.name))}`), reload)}>Remove</button>}
          </li>
        ))}
      </ul>
      {text === null ? (
        <button onClick={() => edit(CONNECTOR, null)}>New connector</button>
      ) : (
        <div className="form card">
          <label>Connector (JSON)<textarea className="code" rows={10} value={text} onChange={(e) => setText(e.target.value)} /></label>
          <div className="row">
            <button disabled={act.busy} onClick={save}>Save</button>
            <button className="link" onClick={() => edit(null, null)}>Cancel</button>
          </div>
        </div>
      )}
    </>
  );
}

/// External approval gates (spec §7; docs/approval-gate-interface.md).
function Gates({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(() => call("GET", "/gates") as Promise<{ name: string; url: string; token_secret: string }[]>, 0, [slug]);
  const [form, setForm] = useState({ name: "", url: "", token_secret: "" });
  const act = useAction();
  if (error === "not allowed") return null;
  return (
    <>
      <h3>Approval gates</h3>
      <ErrorLine error={error ?? act.error} />
      <ul className="list">
        {data?.map((g) => (
          <li key={g.name} className="row wrap">
            <strong>{g.name}</strong> <span className="muted small break">{g.url} · token from {g.token_secret}</span>
            <span className="spacer" />
            <button className="link" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/gates/${encodeURIComponent(g.name)}`), reload)}>Remove</button>
          </li>
        ))}
      </ul>
      <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("PUT", `/gates/${encodeURIComponent(form.name)}`, form), () => { setForm({ name: "", url: "", token_secret: "" }); reload(); }); }}>
        <input aria-label="Gate name" placeholder="name, e.g. torwart" value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} required />
        <input aria-label="Gate URL" placeholder="https://…" value={form.url} onChange={(e) => setForm({ ...form, url: e.target.value })} required />
        <input aria-label="Token secret" placeholder="secret with the token" value={form.token_secret} onChange={(e) => setForm({ ...form, token_secret: e.target.value })} required />
        <button type="submit" disabled={act.busy}>Add gate</button>
      </form>
    </>
  );
}

interface Mirror {
  config: { url: string; user: string } | null;
  boards: { project_id: string; board_id: number; stacks: Record<string, number> }[];
  folders: { project_id: string | null; path: string }[];
  password_secret: string;
}

/// Deck boards mirrored to projects (spec §4). GuildHQ wins conflicts; Deck's version goes to the thread.
function NextcloudMirror({ slug, projects }: { slug: string; projects: Project[] }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(() => call("GET", "/nextcloud") as Promise<Mirror>, 0, [slug]);
  const [cfg, setCfg] = useState<{ url: string; user: string } | null>(null);
  const [board, setBoard] = useState({ project: "", board_id: "", stacks: '{"open": 1, "in_progress": 2, "done": 3}' });
  const [result, setResult] = useState<string | null>(null);
  const [folder, setFolder] = useState({ project: "", path: "" });
  const act = useAction();
  if (error === "not allowed" || !data) return null;
  const current = cfg ?? data.config ?? { url: "", user: "" };
  const name = (id: string) => projects.find((p) => p.id === id)?.name ?? id;
  return (
    <>
      <h3>Nextcloud Deck mirror</h3>
      <p className="muted small">Store the app password as the secret {data.password_secret}.</p>
      <ErrorLine error={act.error} />
      <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("PUT", "/nextcloud", current), () => { setCfg(null); reload(); }); }}>
        <input aria-label="Nextcloud URL" placeholder="https://cloud.example.org" value={current.url} onChange={(e) => setCfg({ ...current, url: e.target.value })} required />
        <input aria-label="Nextcloud user" placeholder="user" value={current.user} onChange={(e) => setCfg({ ...current, user: e.target.value })} required />
        <button type="submit" disabled={act.busy}>Save</button>
        {data.config && <button type="button" disabled={act.busy} onClick={() => act.run(async () => setResult(`${(await call("POST", "/nextcloud/sync")).changed} changes`))}>Sync now</button>}
        {result && <span className="small muted">{result}</span>}
      </form>
      <ul className="list small">
        {data.boards.map((b) => (
          <li key={b.project_id} className="row wrap">
            {name(b.project_id)} ↔ board {b.board_id} <span className="muted">{JSON.stringify(b.stacks)}</span>
            <button className="link" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/projects/${b.project_id}/deck`), reload)}>Unlink</button>
          </li>
        ))}
      </ul>
      <ul className="list small">
        {data.folders.map((f) => (
          <li key={f.project_id ?? ""} className="row wrap">
            Documents of {f.project_id ? name(f.project_id) : "the company"} ↔ folder {f.path}
            <button className="link" disabled={act.busy} onClick={() => act.run(() => call("PUT", "/nextcloud/folders", { project_id: f.project_id, path: null }), reload)}>Unlink</button>
          </li>
        ))}
      </ul>
      {data.config && (
        <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("PUT", "/nextcloud/folders", { project_id: folder.project || null, path: folder.path }), reload); }}>
          <select aria-label="Documents of" value={folder.project} onChange={(e) => setFolder({ ...folder, project: e.target.value })}>
            <option value="">company-wide documents</option>
            {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
          <input aria-label="Nextcloud folder" placeholder="GuildHQ/Docs" value={folder.path} onChange={(e) => setFolder({ ...folder, path: e.target.value })} required />
          <button type="submit" disabled={act.busy}>Link folder</button>
        </form>
      )}
      {data.config && (
        <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("PUT", `/projects/${board.project}/deck`, { board_id: Number(board.board_id), stacks: JSON.parse(board.stacks) }), reload); }}>
          <select aria-label="Project" value={board.project} onChange={(e) => setBoard({ ...board, project: e.target.value })} required>
            <option value="">project…</option>
            {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
          <input aria-label="Board id" inputMode="numeric" placeholder="board id" size={8} value={board.board_id} onChange={(e) => setBoard({ ...board, board_id: e.target.value })} required />
          <input aria-label="Status to stack ids (JSON)" className="code" size={40} value={board.stacks} onChange={(e) => setBoard({ ...board, stacks: e.target.value })} />
          <button type="submit" disabled={act.busy}>Link board</button>
        </form>
      )}
    </>
  );
}

interface Source { id: string; name: string; url: string; commit: string; updated_ms: number }
interface Tpl { source_id: string; path: string; name: string | null; personal: boolean }

/// Template sources pinned to commits (spec §11): moving to a new commit shows the diff first.
function Templates({ slug, done }: { slug: string; done: () => void }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(
    async () => {
      const [sources, templates] = await Promise.all([call("GET", "/templates/sources") as Promise<Source[]>, call("GET", "/templates") as Promise<Tpl[]>]);
      return { sources, templates };
    },
    0,
    [slug],
  );
  const [form, setForm] = useState({ name: "", url: "", commit: "" });
  const [update, setUpdate] = useState<{ id: string; commit: string; diff?: string } | null>(null);
  const act = useAction();
  const refresh = () => { reload(); done(); };
  return (
    <>
      <h3>Agent templates</h3>
      <ErrorLine error={error ?? act.error} />
      {data?.sources.map((s) => (
        <div key={s.id} className="card">
          <div className="row wrap">
            <strong>{s.name}</strong>
            <span className="muted small break">{s.url} @ {s.commit.slice(0, 12)}</span>
            <span className="spacer" />
            <button className="link" onClick={() => setUpdate(update?.id === s.id ? null : { id: s.id, commit: "" })}>Update…</button>
          </div>
          {update?.id === s.id && (
            <div className="form">
              <label>New commit
                <input value={update.commit} onChange={(e) => setUpdate({ id: s.id, commit: e.target.value.trim() })} placeholder="40-character commit hash" />
              </label>
              <div className="row">
                <button disabled={act.busy || !update.commit} onClick={() => act.run(async () => {
                  const r = await call("POST", `/templates/sources/${s.id}/preview`, { commit: update.commit });
                  setUpdate({ ...update, diff: r.diff || "(no template changes)" });
                })}>Show diff</button>
                {update.diff !== undefined && (
                  <button disabled={act.busy} onClick={() => act.run(() => call("PUT", `/templates/sources/${s.id}`, { commit: update.commit }), () => { setUpdate(null); refresh(); })}>
                    Pin this commit
                  </button>
                )}
              </div>
              {update.diff !== undefined && <pre className="doc">{update.diff}</pre>}
            </div>
          )}
          <ul className="list small">
            {data.templates.filter((t) => t.source_id === s.id).map((t) => (
              <li key={t.path}>
                <label className="inline">
                  <input type="checkbox" checked={t.personal} disabled={act.busy}
                    onChange={(e) => act.run(() => call("PUT", `/templates/sources/${s.id}/personal`, { path: t.path, personal: e.target.checked }), refresh)} />
                  {t.name ?? t.path} <span className="muted">— people may use it for personal agents</span>
                </label>
              </li>
            ))}
          </ul>
        </div>
      ))}
      <form className="form card" onSubmit={(e) => { e.preventDefault(); act.run(() => call("POST", "/templates/sources", form), () => { setForm({ name: "", url: "", commit: "" }); refresh(); }); }}>
        <strong>Add a source</strong>
        <label>Name <input value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} required /></label>
        <label>Git URL <input value={form.url} onChange={(e) => setForm({ ...form, url: e.target.value })} placeholder="https://…" required /></label>
        <label>Commit <input value={form.commit} onChange={(e) => setForm({ ...form, commit: e.target.value.trim() })} placeholder="40-character commit hash" required /></label>
        <button type="submit" disabled={act.busy}>Add</button>
      </form>
    </>
  );
}

/// Company-wide settings (spec §4, §12); projects can override them through the API.
function Settings(
  { slug, values, error, agents, done }: { slug: string; values: Record<string, string> | null; error: string | null; agents: { name: string }[]; done: () => void },
) {
  const act = useAction();
  const [language, setLanguage] = useState<string | null>(null);
  if (!values) return <><h3>Settings</h3><ErrorLine error={error} /></>;
  const put = (key: string, value: string) => act.run(() => co(slug)("PUT", `/settings/${key}`, { value }), done);
  return (
    <>
      <h3>Settings</h3>
      <ErrorLine error={act.error} />
      <div className="form">
        {SWITCHES.map(([key, text]) => (
          <label key={key} className="inline">
            <input type="checkbox" checked={values[key] === "on"} disabled={act.busy} onChange={(e) => put(key, e.target.checked ? "on" : "off")} />
            {text}
          </label>
        ))}
        <label>Review before done
          <select value={values.review_gate} disabled={act.busy} onChange={(e) => put("review_gate", e.target.value)}>
            <option value="none">no review</option>
            <option value="human">by a person</option>
            {agents.map((a) => <option key={a.name} value={`agent:${a.name}`}>by agent {a.name}</option>)}
            {agents.map((a) => <option key={`${a.name}+`} value={`agent:${a.name}+human`}>by agent {a.name}, then a person</option>)}
            {values.review_gate.startsWith("agent:") && !agents.some((a) => [`agent:${a.name}`, `agent:${a.name}+human`].includes(values.review_gate)) && (
              <option value={values.review_gate}>{values.review_gate} (missing: people review)</option>
            )}
          </select>
        </label>
        <Limit label="Personal agents per person" value={values.personal_agents_per_person} save={(v) => put("personal_agents_per_person", v)} />
        <Limit label="Monthly tokens per personal agent" value={values.personal_agent_monthly_tokens} save={(v) => put("personal_agent_monthly_tokens", v)} />
        <form className="row" onSubmit={(e) => { e.preventDefault(); if (language) put("agent_language", language); }}>
          <label>Language of agents' texts for people
            <input value={language ?? values.agent_language} onChange={(e) => setLanguage(e.target.value)} placeholder="en" size={6} />
          </label>
          <button type="submit" disabled={act.busy || !language || language === values.agent_language}>Save</button>
        </form>
      </div>
    </>
  );
}

/// Members with role and team lead; instance admins can add people of the instance and create users.
function Members(
  { slug, members, users, me, done }:
  { slug: string; members: Member[]; users: InstanceUser[] | null; me: string; done: () => void },
) {
  const act = useAction();
  const [pick, setPick] = useState("");
  const names = new Map(members.map((m) => [m.user_id, m.name]));
  // Only the changed field: another admin's change to the other one stays.
  const set = (m: Member, patch: { role?: string; reports_to?: string }) =>
    act.run(() => co(slug)("PATCH", `/members/${encodeURIComponent(m.user_id)}`, patch), done);
  const candidates = (users ?? []).filter((u) => !u.disabled && !names.has(u.id));
  return (
    <>
      <ErrorLine error={act.error} />
      <ul className="members">
        {members.map((m) => (
          <li key={m.user_id} className="row wrap">
            <span>{m.name}</span>
            <select aria-label={`Role of ${m.name}`} value={m.role} disabled={act.busy} onChange={(e) => set(m, { role: e.target.value })}>
              {ROLES.map((r) => <option key={r}>{r}</option>)}
            </select>
            <label className="inline small">team lead
              <select value={m.reports_to ?? ""} disabled={act.busy} onChange={(e) => set(m, { reports_to: e.target.value })}>
                <option value="">none</option>
                {members.filter((o) => o.user_id !== m.user_id).map((o) => <option key={o.user_id} value={o.user_id}>{o.name}</option>)}
              </select>
            </label>
            <button className="link" disabled={act.busy} onClick={() => act.run(() => co(slug)("DELETE", `/members/${encodeURIComponent(m.user_id)}`), done)}>remove</button>
            {m.user_id !== me && users?.some((u) => u.id === m.user_id && !u.directory) && <ResetPassword user={m.user_id} />}
          </li>
        ))}
      </ul>
      {users && (
        <div className="row wrap">
          <select aria-label="Person to add" value={pick} onChange={(e) => setPick(e.target.value)}>
            <option value="">add a person…</option>
            {candidates.map((u) => <option key={u.id} value={u.id}>{u.name} ({u.email})</option>)}
          </select>
          <button disabled={!pick} onClick={() => {
            const u = users.find((x) => x.id === pick)!;
            act.run(() => co(slug)("PUT", `/members/${encodeURIComponent(u.id)}`, { name: u.name, role: "member" }), () => { setPick(""); done(); });
          }}>Add as member</button>
        </div>
      )}
      {users && <NewUser done={done} />}
    </>
  );
}

/// Instance admins set a new local password for someone who forgot theirs; their sessions end.
function ResetPassword({ user }: { user: string }) {
  const [password, setPassword] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  const act = useAction();
  if (password === null) {
    return <button className="link small" onClick={() => { setDone(false); setPassword(""); }}>{done ? "password set" : "reset password"}</button>;
  }
  return (
    <form className="row" onSubmit={(e) => {
      e.preventDefault();
      act.run(() => api("PATCH", `/api/users/${encodeURIComponent(user)}`, { password }), () => { setPassword(null); setDone(true); });
    }}>
      <input type="password" aria-label="New password" autoComplete="new-password" minLength={12} value={password}
        onChange={(e) => setPassword(e.target.value)} placeholder="new password, 12+ characters" required />
      <button type="submit" disabled={act.busy}>Set</button>
      <button type="button" className="link" onClick={() => setPassword(null)}>Cancel</button>
      <ErrorLine error={act.error} />
    </form>
  );
}

function NewUser({ done }: { done: () => void }) {
  const [open, setOpen] = useState(false);
  const [email, setEmail] = useState("");
  const [name, setName] = useState("");
  const [password, setPassword] = useState("");
  const act = useAction();
  if (!open) return <button className="link" onClick={() => setOpen(true)}>Create a login for someone new</button>;
  return (
    <form className="card form" onSubmit={(e) => { e.preventDefault(); act.run(() => api("POST", "/api/users", { email, name, password }), () => { setOpen(false); done(); }); }}>
      <label>E-mail<input type="email" value={email} onChange={(e) => setEmail(e.target.value)} required /></label>
      <label>Name<input value={name} onChange={(e) => setName(e.target.value)} required /></label>
      <label>First password (at least 12 characters)<input type="password" autoComplete="new-password" value={password} onChange={(e) => setPassword(e.target.value)} minLength={12} required /></label>
      <ErrorLine error={act.error} />
      <button type="submit" disabled={act.busy}>Create login</button>
    </form>
  );
}

function Mission({ slug, text, error, done }: { slug: string; text: string; error: string | null; done: () => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  const act = useAction();
  return (
    <div className="form">
      <h3>Mission</h3>
      <ErrorLine error={error ?? act.error} />
      <textarea rows={3} value={draft ?? text} onChange={(e) => setDraft(e.target.value)} aria-label="Mission" />
      {draft !== null && <button onClick={() => act.run(() => co(slug)("PUT", "/mission", { text: draft }), () => { setDraft(null); done(); })}>Save mission</button>}
    </div>
  );
}

function SimpleCreate({ label, field, onCreate, done }: { label: string; field: string; onCreate: (v: string) => Promise<unknown>; done: () => void }) {
  const [value, setValue] = useState("");
  const act = useAction();
  return (
    <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => onCreate(value), () => { setValue(""); done(); }); }}>
      <input aria-label={label} placeholder={`${label}: ${field}`} value={value} onChange={(e) => setValue(e.target.value)} required />
      <button type="submit" disabled={act.busy}>{label}</button>
      <ErrorLine error={act.error} />
    </form>
  );
}

function Secrets({ slug, list, error, done }: { slug: string; list: Secret[] | null; error: string | null; done: () => void }) {
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const act = useAction();
  return (
    <>
      <h3>Secrets</h3>
      <ErrorLine error={error ?? act.error} />
      <p className="muted small">Values go in and never come out. Agents get the secrets their AGENT.md lists; CLAUDE_CODE_OAUTH_TOKEN goes to every run.</p>
      <ul>
        {list?.map((s) => (
          <li key={s.name}>
            <code>{s.name}</code> <span className="muted small">{when(s.updated_ms)}</span>{" "}
            <button className="link" onClick={() => act.run(() => co(slug)("DELETE", `/secrets/${encodeURIComponent(s.name)}`), done)}>delete</button>
          </li>
        ))}
      </ul>
      {list && (
        <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => co(slug)("PUT", `/secrets/${encodeURIComponent(name)}`, { value }), () => { setName(""); setValue(""); done(); }); }}>
          <input aria-label="Secret name" placeholder="name, e.g. github:token" value={name} onChange={(e) => setName(e.target.value)} required />
          <input aria-label="Secret value" type="password" autoComplete="off" placeholder="value" value={value} onChange={(e) => setValue(e.target.value)} required />
          <button type="submit" disabled={act.busy}>Set secret</button>
        </form>
      )}
    </>
  );
}

const SCOPES = ["tasks:read", "tasks:write", "comments:write", "agents:read", "runs:read"];

function Keys({ slug, list, error, done }: { slug: string; list: Key[] | null; error: string | null; done: () => void }) {
  const [name, setName] = useState("");
  const [scopes, setScopes] = useState<string[]>(["tasks:read"]);
  const [token, setToken] = useState<string | null>(null);
  const act = useAction();
  return (
    <>
      <h3>Service keys</h3>
      <ErrorLine error={error ?? act.error} />
      {token && (
        <p className="card" role="status">New key (shown once): <code className="break">{token}</code></p>
      )}
      <ul>
        {list?.map((k) => (
          <li key={k.id}>
            {k.name} <span className="muted small">{k.scopes.join(", ")} · {k.revoked_ms ? "revoked" : `last used ${when(k.last_used_ms) || "never"}`}</span>{" "}
            {!k.revoked_ms && <button className="link" onClick={() => act.run(() => co(slug)("POST", `/service-keys/${k.id}/revoke`), done)}>revoke</button>}
          </li>
        ))}
      </ul>
      {list && (
        <form className="form" onSubmit={(e) => { e.preventDefault(); act.run(async () => { const r = await co(slug)("POST", "/service-keys", { name, scopes }); setToken(r.token); }, () => { setName(""); done(); }); }}>
          <input aria-label="Key name" placeholder="key name, e.g. deck-sync" value={name} onChange={(e) => setName(e.target.value)} required />
          <fieldset className="row wrap">
            <legend className="small">Scopes</legend>
            {SCOPES.map((s) => (
              <label key={s} className="inline small">
                <input type="checkbox" checked={scopes.includes(s)} onChange={(e) => setScopes(e.target.checked ? [...scopes, s] : scopes.filter((x) => x !== s))} /> {s}
              </label>
            ))}
          </fieldset>
          <button type="submit" disabled={act.busy || scopes.length === 0}>Create key</button>
        </form>
      )}
    </>
  );
}
