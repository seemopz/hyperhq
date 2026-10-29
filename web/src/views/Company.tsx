import { useEffect, useState, type ReactNode } from "react";
import { api, co, type Goal, type Project } from "../api";
import { usePoll } from "../poll";
import { Button, Card, Empty, ErrorLine, Page, PageHeader, Row, Rows, SaveBar, Section, useAction, when } from "./common";

interface CompanySettings { company: Record<string, string>; projects: { key: string; project_id: string; value: string }[] }
interface Member { user_id: string; name: string; role: string; reports_to: string | null }
interface InstanceUser { id: string; email: string; name: string; instance_admin: boolean; disabled: boolean; directory: boolean }
interface Secret { name: string; updated_ms: number; updated_by: string }
interface Key { id: string; name: string; scopes: string[]; created_ms: number; last_used_ms: number | null; revoked_ms: number | null }

/// A request's value or its error: sections the caller may not see show the API's "not allowed" instead of disappearing.
const settle = <T,>(p: Promise<T>) => p.then((v) => ({ ok: v as T, err: null as string | null })).catch((e) => ({ ok: null as T | null, err: String(e.message ?? e) }));

/// Mission, goals, projects, members, settings and the company's automation.
export function CompanyView({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, reload } = usePoll(
    async () => {
      const [mission, goals, projects, members, settings, agents] = await Promise.all([
        settle(call("GET", "/mission") as Promise<{ text: string | null }>),
        settle(call("GET", "/goals") as Promise<Goal[]>),
        settle(call("GET", "/projects") as Promise<Project[]>),
        settle(call("GET", "/members") as Promise<Member[]>),
        settle(call("GET", "/settings") as Promise<CompanySettings>),
        settle(call("GET", "/agents") as Promise<{ name: string; owner_user_id: string | null }[]>),
      ]);
      const users = await api<InstanceUser[]>("GET", "/api/users").catch(() => null);
      const me = await api<{ user: { id: string } }>("GET", "/auth/me").then((r) => r.user.id).catch(() => "");
      return { mission, goals, projects, members, settings, agents, users, me };
    },
    0,
    [slug],
  );
  if (!data) return null;
  return (
    <Page kind="settings">
      <PageHeader title="Company" />
      <nav className="chips" aria-label="Company sections">
        {SECTIONS.map((name) => <button key={name} onClick={() => jump(name)}>{name}</button>)}
      </nav>
      <Mission slug={slug} text={data.mission.ok?.text ?? ""} error={data.mission.err} done={reload} />
      <Section title="Goals">
        <Card>
          <ErrorLine error={data.goals.err} />
          <Rows>{data.goals.ok?.map((g) => <GoalItem key={g.id} slug={slug} goal={g} goals={data.goals.ok ?? []} done={reload} />)}</Rows>
          <SimpleCreate label="New goal" field="title" onCreate={(title) => call("POST", "/goals", { title })} done={reload} />
        </Card>
      </Section>
      <Section title="Projects">
        <Card>
          <ErrorLine error={data.projects.err} />
          <Rows>
            {data.projects.ok?.map((p) => (
              <ProjectRow key={p.id} slug={slug} project={p} members={data.members.ok ?? []} settings={data.settings.ok} done={reload} />
            ))}
          </Rows>
          <SimpleCreate label="New project" field="name" onCreate={(name) => call("POST", "/projects", { name })} done={reload} />
        </Card>
      </Section>
      <Section title="Members">
        <Card>
          <ErrorLine error={data.members.err} />
          <Members slug={slug} members={data.members.ok ?? []} users={data.users} me={data.me} done={reload} />
        </Card>
      </Section>
      <Settings
        slug={slug}
        values={data.settings.ok?.company ?? null}
        error={data.settings.err}
        agents={(data.agents.ok ?? []).filter((a) => !a.owner_user_id)}
        done={reload}
      />
      <Routines slug={slug} projects={data.projects.ok ?? []} />
      <Templates slug={slug} done={reload} />
      <Gates slug={slug} />
      <NextcloudMirror slug={slug} projects={data.projects.ok ?? []} />
      <AuditLog slug={slug} members={data.members.ok ?? []} />
    </Page>
  );
}

// The page's section titles in order; several sections load on their own, so they are found by text on click.
const SECTIONS = ["Mission", "Goals", "Projects", "Members", "Settings", "Routines", "Agent templates", "Approval gates", "Nextcloud Deck mirror", "Audit log"];

function jump(name: string) {
  [...document.querySelectorAll(".section-head > h2")].find((h) => h.textContent === name)?.closest(".section")?.scrollIntoView({ behavior: "smooth" });
}

const ROLES = ["viewer", "member", "admin"];

/// A goal's status and its parent goal (spec §4: mission → goals → tasks).
function GoalItem({ slug, goal, goals, done }: { slug: string; goal: Goal; goals: Goal[]; done: () => void }) {
  const act = useAction();
  const set = (patch: Partial<Goal>) => act.run(() => co(slug)("PATCH", `/goals/${goal.id}`, patch), done);
  return (
    <Row title={goal.title} trailing={<>
      <select aria-label={`Status of ${goal.title}`} value={goal.status} onChange={(e) => set({ status: e.target.value })}>
        {["active", "achieved", "dropped"].map((s) => <option key={s}>{s}</option>)}
      </select>
      <label className="inline">Part of
        <select value={goal.parent_goal_id ?? ""} onChange={(e) => set({ parent_goal_id: e.target.value })}>
          <option value="">nothing</option>
          {goals.filter((g) => g.id !== goal.id).map((g) => <option key={g.id} value={g.id}>{g.title}</option>)}
        </select>
      </label>
    </>}>
      <ErrorLine error={act.error} />
    </Row>
  );
}

/// A project row; its edit form and its own settings open below it, independently.
function ProjectRow(
  { slug, project, members, settings, done }:
  { slug: string; project: Project; members: Member[]; settings: CompanySettings | null; done: () => void },
) {
  const [edit, setEdit] = useState(false);
  const [open, setOpen] = useState(false);
  const overrides = settings?.projects.filter((o) => o.project_id === project.id) ?? [];
  return (
    <Row title={project.name} meta={project.repo_url ?? project.folder ?? ""} trailing={<>
      <Button variant="ghost" size="sm" onClick={() => setEdit(!edit)} aria-expanded={edit}>Edit</Button>
      {settings && (
        <Button variant="ghost" size="sm" onClick={() => setOpen(!open)} aria-expanded={open}>
          Settings{overrides.length > 0 ? ` (${overrides.length} own)` : ""}
        </Button>
      )}
    </>}>
      {edit && <ProjectEdit slug={slug} project={project} members={members} close={() => setEdit(false)} done={done} />}
      {open && settings && <ProjectSettings slug={slug} project={project.id} company={settings.company} overrides={overrides} done={done} />}
    </Row>
  );
}

const RIGHTS = ["read", "write", "manage"];

/// Name, description, repository or folder (company admins only), and per-project rights (spec §14).
function ProjectEdit({ slug, project, members, close, done }: { slug: string; project: Project; members: Member[]; close: () => void; done: () => void }) {
  const [f, setF] = useState(project);
  const [rights, setRights] = useState<{ user_id: string; right: string }[] | null>(null);
  const [library, setLibrary] = useState<string[]>([]);
  const act = useAction();
  const call = co(slug);
  const loadRights = () => (call("GET", `/projects/${project.id}/rights`) as Promise<{ user_id: string; right: string }[]>).then(setRights);
  // Mounted when the row opens it: rights and the connector library load once per opening.
  useEffect(() => {
    act.run(loadRights, () => {});
    (call("GET", "/connectors") as Promise<{ name: string }[]>).then((l) => setLibrary(l.map((x) => x.name))).catch(() => setLibrary([]));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const changed = (k: keyof Project) => (f[k] ?? "") !== (project[k] ?? "");
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    const patch: Record<string, unknown> = {};
    for (const k of ["name", "description", "repo_url", "folder"] as const) if (changed(k)) patch[k] = f[k] ?? "";
    if (f.connectors.join() !== project.connectors.join()) patch.connectors = f.connectors;
    act.run(() => call("PATCH", `/projects/${project.id}`, patch), () => { close(); done(); });
  };
  const setRight = (user: string, right: string) =>
    act.run(
      () => (right ? call("PUT", `/projects/${project.id}/rights/${encodeURIComponent(user)}`, { right }) : call("DELETE", `/projects/${project.id}/rights/${encodeURIComponent(user)}`)),
      loadRights,
    );
  const own = new Map(rights?.map((r) => [r.user_id, r.right]));
  return (
    <Card>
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
          <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
          <Button onClick={close}>Cancel</Button>
        </div>
      </form>
      <ErrorLine error={act.error} />
      <fieldset>
        <legend>Rights in this project</legend>
        <p className="hint">{members.length ? "Without an entry the company role applies." : "The company has no members yet."}</p>
        <Rows>
          {members.map((m) => (
            <Row key={m.user_id} title={m.name} meta={m.role} trailing={
              <select aria-label={`Right of ${m.name} in ${project.name}`} value={own.get(m.user_id) ?? ""} disabled={act.busy || rights === null}
                onChange={(e) => setRight(m.user_id, e.target.value)}>
                <option value="">company role</option>
                {RIGHTS.map((r) => <option key={r}>{r}</option>)}
              </select>
            } />
          ))}
        </Rows>
      </fieldset>
    </Card>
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
    <Section title="Routines" actions={editing !== "new" && <Button variant="primary" size="sm" onClick={() => setEditing("new")}>New routine</Button>}>
      <ErrorLine error={error ?? act.error} />
      {data && data.routines.length > 0 && (
        <Card>
          <Rows>
            {data.routines.map((r) => (
              <Row key={r.id} title={r.name}
                meta={<>
                  {r.cron ?? "by hand"} → {r.task_title}{r.assignee_agent_id ? ` @${names.get(r.assignee_agent_id) ?? "agent"}` : ""} · {r.overlap}
                  {r.webhook ? " · webhook" : ""}
                  {r.enabled && r.next_fire_ms ? ` · next ${when(r.next_fire_ms)}` : ""}
                  {r.last_fired_ms ? ` · last ${when(r.last_fired_ms)}` : ""}
                </>}
                trailing={<>
                  <label className="inline">
                    <input type="checkbox" checked={r.enabled} disabled={act.busy}
                      onChange={(e) => act.run(() => call("PATCH", `/routines/${r.id}`, { enabled: e.target.checked }), reload)} /> Enabled
                  </label>
                  <Button variant="ghost" size="sm" disabled={act.busy} onClick={() => act.run(() => call("POST", `/routines/${r.id}/fire`), reload)}>Run now</Button>
                  <Button variant="ghost" size="sm" onClick={() => setEditing(editing === r.id ? null : r.id)} aria-expanded={editing === r.id}>Edit</Button>
                  <Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/routines/${r.id}`), reload)}>Delete</Button>
                </>}>
                {hook?.id === r.id && (
                  <p className="break" role="status">
                    POST to <code>{hook.url}</code> with the header <code>{hook.header}: {hook.token}</code>. The token is shown only now.
                  </p>
                )}
                {editing === r.id && (
                  <RoutineForm slug={slug} routine={r} agents={data.agents} projects={projects} done={() => { setEditing(null); reload(); }}>
                    <Button disabled={act.busy} onClick={() => webhook(r, !r.webhook)}>{r.webhook ? "Remove webhook" : "Add webhook"}</Button>
                  </RoutineForm>
                )}
              </Row>
            ))}
          </Rows>
        </Card>
      )}
      {editing === "new" && (
        <RoutineForm slug={slug} agents={data?.agents ?? []} projects={projects} done={() => { setEditing(null); reload(); }} />
      )}
    </Section>
  );
}

/// Creates or edits a routine; `children` adds actions next to Save (the webhook switch).
function RoutineForm(
  { slug, routine, agents, projects, done, children }:
  { slug: string; routine?: Routine; agents: { id: string; name: string }[]; projects: Project[]; done: () => void; children?: ReactNode },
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
  const submit = () =>
    act.run(() => (routine ? co(slug)("PATCH", `/routines/${routine.id}`, f) : co(slug)("POST", "/routines", { ...f, enabled: false })), done);
  return (
    <Card title={routine ? undefined : "New routine"} onSubmit={submit}>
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
      <div className="row wrap">
        <Button variant="primary" type="submit" disabled={act.busy}>{routine ? "Save" : "Create (disabled until you enable it)"}</Button>
        <Button onClick={done}>Cancel</Button>
        {children}
      </div>
    </Card>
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
    <Section title="Audit log">
      <Card>
        <ErrorLine error={act.error} />
        {entries === null ? <Button variant="ghost" size="sm" onClick={load}>Show the audit log</Button> : (
          <>
            <Rows>
              {entries.map((e) => (
                <Row key={e.seq} title={e.action}
                  meta={<>{when(e.ts_ms)} · {names.get(e.actor_id) ?? `${e.actor_kind === "human" ? "person" : e.actor_kind} …${e.actor_id.slice(-6)}`}</>}>
                  <span className="hint pre">{JSON.stringify(e.detail)}</span>
                </Row>
              ))}
            </Rows>
            {more && <Button variant="ghost" size="sm" disabled={act.busy} onClick={load}>Older entries</Button>}
          </>
        )}
      </Card>
    </Section>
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
  const act = useAction();
  const call = co(slug);
  const own = new Map(overrides.map((o) => [o.key, o.value]));
  const set = (key: string, value: string) =>
    act.run(
      () => (value === "" ? call("DELETE", `/projects/${project}/settings/${key}`) : call("PUT", `/settings/${key}`, { value, project_id: project })),
      done,
    );
  return (
    <Card>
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
    </Card>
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
/// MCP servers the company's agents may use (own page in the navigation).
export function ConnectorsView({ slug }: { slug: string }) {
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
    <Page kind="settings">
      <PageHeader title="Connectors" meta={<span>Agents list the ones they use under <code>connectors:</code> in their AGENT.md.</span>}
        actions={text === null && <Button variant="primary" onClick={() => edit(CONNECTOR, null)}>New connector</Button>} />
      <ErrorLine error={error ?? act.error} />
      {text !== null && (
        <Card title={from ? `Edit ${from}` : "New connector"}>
          <label>Connector (JSON)<textarea className="code" rows={10} value={text} onChange={(e) => setText(e.target.value)} /></label>
          <div className="row">
            <Button variant="primary" disabled={act.busy} onClick={save}>Save</Button>
            <Button onClick={() => edit(null, null)}>Cancel</Button>
          </div>
        </Card>
      )}
      {data?.length === 0 && <Empty title="No connectors yet." />}
      {!!data?.length && <Card>
        <Rows>
          {data?.map((k) => (
            <Row key={String(k.name)} title={String(k.name)} meta={`${String(k.kind)} ${String(k.command ?? k.url ?? "")}`}
              trailing={"env" in k && <>
                <Button variant="ghost" size="sm" onClick={() => edit(JSON.stringify(k, null, 2), String(k.name))}>Edit</Button>
                <Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/connectors/${encodeURIComponent(String(k.name))}`), reload)}>Remove</Button>
              </>} />
          ))}
        </Rows>
      </Card>}
    </Page>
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
    <Section title="Approval gates">
      <Card>
        <ErrorLine error={error ?? act.error} />
        <Rows>
          {data?.map((g) => (
            <Row key={g.name} title={g.name} meta={<span className="break">{g.url} · token from {g.token_secret}</span>}
              trailing={<Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/gates/${encodeURIComponent(g.name)}`), reload)}>Remove</Button>} />
          ))}
        </Rows>
        <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("PUT", `/gates/${encodeURIComponent(form.name)}`, form), () => { setForm({ name: "", url: "", token_secret: "" }); reload(); }); }}>
          <input aria-label="Gate name" placeholder="name, e.g. torwart" value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} required />
          <input aria-label="Gate URL" placeholder="https://…" value={form.url} onChange={(e) => setForm({ ...form, url: e.target.value })} required />
          <input aria-label="Token secret" placeholder="secret with the token" value={form.token_secret} onChange={(e) => setForm({ ...form, token_secret: e.target.value })} required />
          <Button variant="primary" type="submit" disabled={act.busy}>Add gate</Button>
        </form>
      </Card>
    </Section>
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
    <Section title="Nextcloud Deck mirror">
      <Card>
        <p className="hint">Store the app password as the secret {data.password_secret}.</p>
        <ErrorLine error={act.error} />
        <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("PUT", "/nextcloud", current), () => { setCfg(null); reload(); }); }}>
          <input aria-label="Nextcloud URL" placeholder="https://cloud.example.org" value={current.url} onChange={(e) => setCfg({ ...current, url: e.target.value })} required />
          <input aria-label="Nextcloud user" placeholder="user" value={current.user} onChange={(e) => setCfg({ ...current, user: e.target.value })} required />
          <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
          {data.config && <Button disabled={act.busy} onClick={() => act.run(async () => setResult(`${(await call("POST", "/nextcloud/sync")).changed} changes`))}>Sync now</Button>}
          {result && <span className="meta">{result}</span>}
        </form>
        <Rows>
          {data.boards.map((b) => (
            <Row key={`board:${b.project_id}`} title={<>{name(b.project_id)} ↔ board {b.board_id}</>} meta={JSON.stringify(b.stacks)}
              trailing={<Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => call("DELETE", `/projects/${b.project_id}/deck`), reload)}>Unlink</Button>} />
          ))}
          {data.folders.map((f) => (
            <Row key={`folder:${f.project_id ?? ""}`} title={<>Documents of {f.project_id ? name(f.project_id) : "the company"} ↔ folder {f.path}</>}
              trailing={<Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => call("PUT", "/nextcloud/folders", { project_id: f.project_id, path: null }), reload)}>Unlink</Button>} />
          ))}
        </Rows>
        {/* Secondary: the card's one primary step is saving the connection. */}
        {data.config && (
          <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => call("PUT", "/nextcloud/folders", { project_id: folder.project || null, path: folder.path }), reload); }}>
            <select aria-label="Documents of" value={folder.project} onChange={(e) => setFolder({ ...folder, project: e.target.value })}>
              <option value="">company-wide documents</option>
              {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
            </select>
            <input aria-label="Nextcloud folder" placeholder="GuildHQ/Docs" value={folder.path} onChange={(e) => setFolder({ ...folder, path: e.target.value })} required />
            <Button type="submit" disabled={act.busy}>Link folder</Button>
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
            <Button type="submit" disabled={act.busy}>Link board</Button>
          </form>
        )}
      </Card>
    </Section>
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
    <Section title="Agent templates">
      <ErrorLine error={error ?? act.error} />
      {data?.sources.map((s) => (
        <Card key={s.id} title={s.name}>
          <div className="row wrap">
            <span className="meta break">{s.url} @ {s.commit.slice(0, 12)}</span>
            <span className="spacer" />
            <Button size="sm" onClick={() => setUpdate(update?.id === s.id ? null : { id: s.id, commit: "" })} aria-expanded={update?.id === s.id}>Update…</Button>
          </div>
          {update?.id === s.id && (
            <div className="form">
              <label>New commit
                <input value={update.commit} onChange={(e) => setUpdate({ id: s.id, commit: e.target.value.trim() })} placeholder="40-character commit hash" />
              </label>
              <div className="row">
                <Button disabled={act.busy || !update.commit} onClick={() => act.run(async () => {
                  const r = await call("POST", `/templates/sources/${s.id}/preview`, { commit: update.commit });
                  setUpdate({ ...update, diff: r.diff || "(no template changes)" });
                })}>Show diff</Button>
                {update.diff !== undefined && (
                  <Button variant="primary" disabled={act.busy} onClick={() => act.run(() => call("PUT", `/templates/sources/${s.id}`, { commit: update.commit }), () => { setUpdate(null); refresh(); })}>
                    Pin this commit
                  </Button>
                )}
              </div>
              {update.diff !== undefined && <pre className="doc">{update.diff}</pre>}
            </div>
          )}
          <Rows>
            {data.templates.filter((t) => t.source_id === s.id).map((t) => (
              <Row key={t.path} title={
                <label className="inline">
                  <input type="checkbox" checked={t.personal} disabled={act.busy}
                    onChange={(e) => act.run(() => call("PUT", `/templates/sources/${s.id}/personal`, { path: t.path, personal: e.target.checked }), refresh)} />
                  {t.name ?? t.path} <span className="meta">— people may use it for personal agents</span>
                </label>
              } />
            ))}
          </Rows>
        </Card>
      ))}
      <Card title="Add a source" onSubmit={() => act.run(() => call("POST", "/templates/sources", form), () => { setForm({ name: "", url: "", commit: "" }); refresh(); })}>
        <label>Name <input value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} required /></label>
        <label>Git URL <input value={form.url} onChange={(e) => setForm({ ...form, url: e.target.value })} placeholder="https://…" required /></label>
        <label>Commit <input value={form.commit} onChange={(e) => setForm({ ...form, commit: e.target.value.trim() })} placeholder="40-character commit hash" required /></label>
        <Button variant="primary" type="submit" disabled={act.busy}>Add</Button>
      </Card>
    </Section>
  );
}

// Typed values wait for the save bar; the switches and the review select save on change.
const DRAFTED = [
  ["personal_agents_per_person", "Personal agents per person"],
  ["personal_agent_monthly_tokens", "Monthly tokens per personal agent"],
  ["agent_language", "Language of agents' texts for people"],
];

/// Company-wide settings (spec §4, §12); projects can override them through the API.
function Settings(
  { slug, values, error, agents, done }: { slug: string; values: Record<string, string> | null; error: string | null; agents: { name: string }[]; done: () => void },
) {
  const act = useAction();
  const bar = useAction();
  const [draft, setDraft] = useState<Record<string, string>>({});
  if (!values) return <Section title="Settings"><ErrorLine error={error} /></Section>;
  const send = (key: string, value: string) => co(slug)("PUT", `/settings/${key}`, { value });
  const put = (key: string, value: string) => act.run(() => send(key, value), done);
  // An empty language is never saved.
  const changed = Object.entries(draft).filter(([k, v]) => v !== values[k] && (k !== "agent_language" || v));
  const save = () =>
    bar.run(async () => { for (const [k, v] of changed) await send(k, v); }, async () => { await done(); setDraft({}); });
  return (
    <Section title="Settings">
      <Card>
        <ErrorLine error={act.error} />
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
        <div className="grid3">
          {DRAFTED.map(([key, label]) => (
            <label key={key}>{label}
              <input inputMode={key === "agent_language" ? undefined : "numeric"} placeholder={key === "agent_language" ? "en" : undefined}
                value={draft[key] ?? values[key]} onChange={(e) => setDraft({ ...draft, [key]: e.target.value })} />
            </label>
          ))}
        </div>
      </Card>
      {changed.length > 0 && <SaveBar busy={bar.busy} error={bar.error} onSave={save} onDiscard={() => setDraft({})} />}
    </Section>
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
      <Rows>
        {members.map((m) => (
          <Row key={m.user_id} title={m.name} trailing={<>
            <select aria-label={`Role of ${m.name}`} value={m.role} disabled={act.busy} onChange={(e) => set(m, { role: e.target.value })}>
              {ROLES.map((r) => <option key={r}>{r}</option>)}
            </select>
            <label className="inline">Team lead
              <select value={m.reports_to ?? ""} disabled={act.busy} onChange={(e) => set(m, { reports_to: e.target.value })}>
                <option value="">none</option>
                {members.filter((o) => o.user_id !== m.user_id).map((o) => <option key={o.user_id} value={o.user_id}>{o.name}</option>)}
              </select>
            </label>
            {m.user_id !== me && users?.some((u) => u.id === m.user_id && !u.directory) && <ResetPassword user={m.user_id} />}
            <Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => co(slug)("DELETE", `/members/${encodeURIComponent(m.user_id)}`), done)}>Remove</Button>
          </>} />
        ))}
      </Rows>
      {users && (
        <div className="row wrap">
          <select aria-label="Person to add" value={pick} onChange={(e) => setPick(e.target.value)}>
            <option value="">add a person…</option>
            {candidates.map((u) => <option key={u.id} value={u.id}>{u.name} ({u.email})</option>)}
          </select>
          <Button variant="primary" disabled={!pick} onClick={() => {
            const u = users.find((x) => x.id === pick)!;
            act.run(() => co(slug)("PUT", `/members/${encodeURIComponent(u.id)}`, { name: u.name, role: "member" }), () => { setPick(""); done(); });
          }}>Add as member</Button>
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
    return (
      <>
        {done && <span className="meta">Password set</span>}
        <Button variant="ghost" size="sm" onClick={() => { setDone(false); setPassword(""); }}>Reset password</Button>
      </>
    );
  }
  return (
    <form className="row wrap" onSubmit={(e) => {
      e.preventDefault();
      act.run(() => api("PATCH", `/api/users/${encodeURIComponent(user)}`, { password }), () => { setPassword(null); setDone(true); });
    }}>
      <input type="password" aria-label="New password" autoComplete="new-password" minLength={12} value={password}
        onChange={(e) => setPassword(e.target.value)} placeholder="new password, 12+ characters" required />
      <Button variant="primary" size="sm" type="submit" disabled={act.busy}>Set</Button>
      <Button size="sm" onClick={() => setPassword(null)}>Cancel</Button>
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
  if (!open) return <Button variant="ghost" size="sm" onClick={() => setOpen(true)}>Create a login for someone new</Button>;
  return (
    <form className="form" onSubmit={(e) => { e.preventDefault(); act.run(() => api("POST", "/api/users", { email, name, password }), () => { setOpen(false); done(); }); }}>
      <label>E-mail<input type="email" value={email} onChange={(e) => setEmail(e.target.value)} required /></label>
      <label>Name<input value={name} onChange={(e) => setName(e.target.value)} required /></label>
      <label>First password (at least 12 characters)<input type="password" autoComplete="new-password" value={password} onChange={(e) => setPassword(e.target.value)} minLength={12} required /></label>
      <ErrorLine error={act.error} />
      <Button variant="primary" type="submit" disabled={act.busy}>Create login</Button>
    </form>
  );
}

function Mission({ slug, text, error, done }: { slug: string; text: string; error: string | null; done: () => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  const act = useAction();
  return (
    <Section title="Mission">
      <Card>
        <ErrorLine error={error ?? act.error} />
        <textarea rows={3} value={draft ?? text} onChange={(e) => setDraft(e.target.value)} aria-label="Mission" />
        {draft !== null && <Button variant="primary" onClick={() => act.run(() => co(slug)("PUT", "/mission", { text: draft }), () => { setDraft(null); done(); })}>Save mission</Button>}
      </Card>
    </Section>
  );
}

function SimpleCreate({ label, field, onCreate, done }: { label: string; field: string; onCreate: (v: string) => Promise<unknown>; done: () => void }) {
  const [value, setValue] = useState("");
  const act = useAction();
  return (
    <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => onCreate(value), () => { setValue(""); done(); }); }}>
      <input aria-label={label} placeholder={`${label}: ${field}`} value={value} onChange={(e) => setValue(e.target.value)} required />
      <Button variant="primary" type="submit" disabled={act.busy}>{label}</Button>
      <ErrorLine error={act.error} />
    </form>
  );
}

/// Secrets for agents and service keys for other programs (own page in the navigation).
export function SecretsView({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, reload } = usePoll(
    async () => {
      const [secrets, keys] = await Promise.all([
        settle(call("GET", "/secrets") as Promise<Secret[]>),
        settle(call("GET", "/service-keys") as Promise<Key[]>),
      ]);
      return { secrets, keys };
    },
    0,
    [slug],
  );
  return (
    <Page kind="settings">
      <PageHeader title="Secrets" meta="Values go in and never come out." />
      {data && <>
        <Secrets slug={slug} list={data.secrets.ok} error={data.secrets.err} done={reload} />
        <Keys slug={slug} list={data.keys.ok} error={data.keys.err} done={reload} />
      </>}
    </Page>
  );
}

function Secrets({ slug, list, error, done }: { slug: string; list: Secret[] | null; error: string | null; done: () => void }) {
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const act = useAction();
  return (
    <Section title="For agents">
      <Card>
        <ErrorLine error={error ?? act.error} />
        <p className="hint">Agents get the secrets their AGENT.md lists; CLAUDE_CODE_OAUTH_TOKEN goes to every run.</p>
        <Rows>
          {list?.map((s) => (
            <Row key={s.name} title={<code>{s.name}</code>} meta={when(s.updated_ms)}
              trailing={<Button variant="danger" size="sm" onClick={() => act.run(() => co(slug)("DELETE", `/secrets/${encodeURIComponent(s.name)}`), done)}>Delete</Button>} />
          ))}
        </Rows>
        {list && (
          <form className="row wrap" onSubmit={(e) => { e.preventDefault(); act.run(() => co(slug)("PUT", `/secrets/${encodeURIComponent(name)}`, { value }), () => { setName(""); setValue(""); done(); }); }}>
            <input aria-label="Secret name" placeholder="name, e.g. github:token" value={name} onChange={(e) => setName(e.target.value)} required />
            <input aria-label="Secret value" type="password" autoComplete="off" placeholder="value" value={value} onChange={(e) => setValue(e.target.value)} required />
            <Button variant="primary" type="submit" disabled={act.busy}>Set secret</Button>
          </form>
        )}
      </Card>
    </Section>
  );
}

const SCOPES = ["tasks:read", "tasks:write", "comments:write", "agents:read", "runs:read"];

function Keys({ slug, list, error, done }: { slug: string; list: Key[] | null; error: string | null; done: () => void }) {
  const [name, setName] = useState("");
  const [scopes, setScopes] = useState<string[]>(["tasks:read"]);
  const [token, setToken] = useState<string | null>(null);
  const act = useAction();
  return (
    <Section title="Service keys">
      {token && (
        <Card><p role="status">New key (shown once): <code className="break">{token}</code></p></Card>
      )}
      <Card>
        <ErrorLine error={error ?? act.error} />
        <Rows>
          {list?.map((k) => (
            <Row key={k.id} title={k.name} meta={`${k.scopes.join(", ")} · ${k.revoked_ms ? "revoked" : `last used ${when(k.last_used_ms) || "never"}`}`}
              trailing={!k.revoked_ms && <Button variant="danger" size="sm" onClick={() => act.run(() => co(slug)("POST", `/service-keys/${k.id}/revoke`), done)}>Revoke</Button>} />
          ))}
        </Rows>
        {list && (
          <form className="form" onSubmit={(e) => { e.preventDefault(); act.run(async () => { const r = await co(slug)("POST", "/service-keys", { name, scopes }); setToken(r.token); }, () => { setName(""); done(); }); }}>
            <input aria-label="Key name" placeholder="key name, e.g. deck-sync" value={name} onChange={(e) => setName(e.target.value)} required />
            <fieldset className="row wrap">
              <legend>Scopes</legend>
              {SCOPES.map((s) => (
                <label key={s} className="inline">
                  <input type="checkbox" checked={scopes.includes(s)} onChange={(e) => setScopes(e.target.checked ? [...scopes, s] : scopes.filter((x) => x !== s))} /> {s}
                </label>
              ))}
            </fieldset>
            <Button variant="primary" type="submit" disabled={act.busy || scopes.length === 0}>Create key</Button>
          </form>
        )}
      </Card>
    </Section>
  );
}
