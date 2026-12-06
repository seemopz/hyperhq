import { useState } from "react";
import { untriaged } from "../board";
import { co, type Agent, type Department, type Member, type Project, type Task } from "../api";
import { activeProjects } from "./company/model";
import { href } from "../router";
import { usePoll } from "../poll";
import { NewAgent, orgOrder } from "./Agents";
import { percent, tok, type Report } from "./Costs";
import { Button, Empty, ErrorLine, Field, Leader, Modal, Pane, useAction, useShell, useToast } from "./common";
import { DepartmentCredential } from "./company/Credentials";
import { Grants } from "./company/Grants";
import { Routines } from "./company/Routines";
import { Confirm, FormActions, SectionPane } from "./company/parts";
import "./Company.css";

const leadName = (d: Department, agents: Agent[], people: Map<string, string>) =>
  d.lead_user_id ? people.get(d.lead_user_id) ?? d.lead_user_id
    : d.lead_agent_id ? `@${agents.find((a) => a.id === d.lead_agent_id)?.name ?? "agent"}` : null;

/// The company's departments, each with its lead and its agents in reporting order (the org chart).
export function Departments() {
  const { role } = useShell();
  const { data, error, reload } = usePoll(
    async () => {
      const [departments, agents, members] = await Promise.all([
        co("GET", "/departments") as Promise<Department[]>,
        co("GET", "/agents") as Promise<Agent[]>,
        (co("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
      ]);
      return { departments, agents, members };
    },
    30_000,
    [],
  );
  const [creating, setCreating] = useState(false);
  const people = new Map(data?.members.map((m) => [m.user_id, m.name]));
  return (
    <SectionPane title={`departments${data ? ` ${data.departments.length}` : ""}`} className="flush">
      <div className="tools">
        {role === "admin" && <Button variant="primary" onClick={() => setCreating(true)}>New department</Button>}
        <span className="muted fill">Every agent, project, routine and task belongs to one department.</span>
      </div>
      <ErrorLine error={error} />
      {data?.departments.map((d) => {
        const agents = data.agents.filter((a) => a.department_id === d.id);
        return (
          <div key={d.id} className="co-line stack gap2">
            <span className="row wrap">
              <a href={href({ view: "department", id: d.id })}>{d.name}</a>
              <span className="muted">lead {leadName(d, data.agents, people) ?? "nobody"} · {d.members.length} people · {agents.length} agents</span>
            </span>
            {d.description && <span className="muted">{d.description}</span>}
            {orgOrder(agents).map(({ agent: a, branch }) => (
              <span key={a.id}>
                <span className="muted" aria-hidden="true">{branch}</span>
                <a href={href({ view: "agent", id: a.id })}>{a.name}</a>
                {a.id === d.lead_agent_id && <> <span className="chip">lead</span></>}
                {a.title && <span className="muted"> {a.title}</span>}
              </span>
            ))}
          </div>
        );
      })}
      {creating && <DepartmentForm close={() => setCreating(false)} done={reload} />}
    </SectionPane>
  );
}

/// Name and description; with `lead` (admins) also who leads it (one person or one agent) and how many runs it may hold.
function DepartmentForm(
  { department, lead, members = [], agents = [], close, done }:
  { department?: Department; lead?: boolean; members?: Member[]; agents?: Agent[]; close: () => void; done: () => unknown },
) {
  const [name, setName] = useState(department?.name ?? "");
  const [description, setDescription] = useState(department?.description ?? "");
  // "u:<id>" a person, "a:<id>" an agent, "" nobody.
  const was = department?.lead_user_id ? `u:${department.lead_user_id}` : department?.lead_agent_id ? `a:${department.lead_agent_id}` : "";
  const [who, setWho] = useState(was);
  const [limit, setLimit] = useState(String(department?.run_limit ?? ""));
  const act = useAction();
  const save = () =>
    act.run(async () => {
      const body: Record<string, string | number> = { name: name.trim(), description };
      if (lead && who !== was) body[who.startsWith("a:") ? "lead_agent_id" : "lead_user_id"] = who.slice(2);
      // 0 lifts the limit.
      if (lead && limit !== String(department?.run_limit ?? "")) body.run_limit = Math.trunc(Number(limit));
      await (department ? co("PATCH", `/departments/${department.id}`, body) : co("POST", "/departments", body));
    }, async () => { await done(); close(); });
  return (
    <Modal title={department ? `edit ${department.name}` : "new department"} onClose={close} narrow>
      <form className="stack" onSubmit={(e) => { e.preventDefault(); save(); }}>
        <Field label="Name"><input value={name} onChange={(e) => setName(e.target.value)} required autoComplete="off" autoFocus /></Field>
        <Field label="Description"><textarea className="prose" rows={3} value={description} onChange={(e) => setDescription(e.target.value)} /></Field>
        {lead && (
          <Field label="Lead" hint="Triages the inbox. A person also decides the department's approvals; with an agent or nobody they go to the admins.">
            <select value={who} onChange={(e) => setWho(e.target.value)}>
              <option value="">nobody</option>
              <optgroup label="People">{members.map((m) => <option key={m.user_id} value={`u:${m.user_id}`}>{m.name}</option>)}</optgroup>
              <optgroup label="Agents">{agents.map((a) => <option key={a.id} value={`a:${a.id}`}>{a.name}</option>)}</optgroup>
            </select>
          </Field>
        )}
        {lead && (
          <Field label="Runs at once" hint="How many of the department's tasks agents may work on at the same time. Empty or 0: only the company's limit.">
            <input type="number" min={0} step={1} value={limit} onChange={(e) => setLimit(e.target.value)} />
          </Field>
        )}
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save={department ? "Save" : "Create"} close={close} />
      </form>
    </Modal>
  );
}

/// A department's projects; archived ones only as a count (the Projects page lists them).
export function DepartmentProjects({ projects }: { projects: Project[] }) {
  const active = activeProjects(projects);
  const archived = projects.length - active.length;
  return (
    <Pane name="projects" title={`projects ${active.length}`} className="full co">
      {active.length === 0 && <p className="muted">No projects. An admin moves one here on the Projects page.</p>}
      {active.map((p) => <div key={p.id} className="co-line">{p.name} <span className="muted">{p.description}</span></div>)}
      {archived > 0 && <p className="muted">{archived} archived: on the Projects page under Show archived.</p>}
    </Pane>
  );
}

/// One department: its lead, limits, inbox (handed-over tasks nobody took yet), people, agents, projects, grants and routines.
export function DepartmentView({ id }: { id: string }) {
  const { role, leads } = useShell();
  const toast = useToast();
  const { data, error, reload } = usePoll(
    async () => {
      const [departments, agents, members, projects, tasks, usage] = await Promise.all([
        co("GET", "/departments") as Promise<Department[]>,
        co("GET", "/agents") as Promise<Agent[]>,
        (co("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
        (co("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
        co("GET", "/tasks") as Promise<Task[]>,
        (co("GET", "/usage") as Promise<Report>).catch(() => null),
      ]);
      return { departments, agents, members, projects, tasks, usage };
    },
    15_000,
    [id],
  );
  const act = useAction();
  const [popup, setPopup] = useState<null | "edit" | "merge" | "delete" | "agent">(null);
  const [into, setInto] = useState("");
  const d = data?.departments.find((x) => x.id === id);
  if (!data || !d) {
    return <SectionPane title="department">{data ? <Empty title="No such department." /> : <ErrorLine error={error} />}</SectionPane>;
  }
  const admin = role === "admin";
  const runs = admin || leads.includes(id);
  const people = new Map(data.members.map((m) => [m.user_id, m.name]));
  const agents = data.agents.filter((a) => a.department_id === id);
  const projects = data.projects.filter((p) => p.department_id === id);
  const inbox = untriaged(data.tasks, id);
  const others = data.departments.filter((x) => x.id !== id);
  const outside = data.members.filter((m) => !d.members.includes(m.user_id));
  const budget = data.usage?.budgets.find((b) => b.scope === "department" && b.id === id);
  const call = (method: string, path: string, body?: unknown) => act.run(() => co(method, path, body), reload);
  const gone = () => (location.hash = href({ view: "departments" }));
  return (
    <>
      <SectionPane title={`department ${d.name}`}>
        <div className="stack">
          {d.description ? <p>{d.description}</p> : <p className="muted">No description.</p>}
          <Leader label="lead">{leadName(d, data.agents, people) ?? <span className="muted">nobody: approvals go to the admins</span>}</Leader>
          <Leader label="budget this month">
            {budget ? `${tok(budget.used)} / ${tok(budget.monthly_tokens)} tokens (${percent(budget.used, budget.monthly_tokens)} %)` : <span className="muted">none</span>}
            {admin && <> · <a href={href({ view: "costs" })}>set on Costs</a></>}
          </Leader>
          <Leader label="runs at once">{d.run_limit ?? <span className="muted">no limit of its own</span>}</Leader>
          <ErrorLine error={error ?? act.error} />
          <div className="row wrap">
            {runs && <Button onClick={() => setPopup("edit")}>Edit</Button>}
            {admin && others.length > 0 && <Button onClick={() => { setInto(others[0].id); setPopup("merge"); }}>Merge into…</Button>}
            {admin && others.length > 0 && <Button variant="danger" onClick={() => setPopup("delete")}>Delete</Button>}
            <a className="btn ghost" href={href({ view: "departments" })}>← departments</a>
          </div>
        </div>
      </SectionPane>
      <Pane name="inbox" title={`inbox ${inbox.length}`} className="full co">
        {inbox.length === 0 && <p className="muted">Nothing waits. Tasks handed to this department land here until someone is given them.</p>}
        {inbox.map((t) => (
          <div key={t.id} className="co-line row wrap">
            <a className="fill" href={href({ view: "task", id: t.id })}>{t.title}</a>
            <select aria-label={`Project of ${t.title}`} value={t.project_id ?? ""} disabled={act.busy}
              onChange={(e) => call("PATCH", `/tasks/${t.id}`, { project_id: e.target.value })}>
              <option value="">no project</option>
              {activeProjects(projects, t.project_id).map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
            </select>
            <select aria-label={`Give ${t.title} to`} value="" disabled={act.busy}
              onChange={(e) => call("PATCH", `/tasks/${t.id}`, e.target.value.startsWith("a:") ? { assignee_agent_id: e.target.value.slice(2) } : { assignee_user_id: e.target.value.slice(2) })}>
              <option value="">give to…</option>
              <optgroup label="Agents">{agents.map((a) => <option key={a.id} value={`a:${a.id}`}>{a.name}</option>)}</optgroup>
              <optgroup label="People">{d.members.map((u) => <option key={u} value={`u:${u}`}>{people.get(u) ?? u}</option>)}</optgroup>
            </select>
          </div>
        ))}
      </Pane>
      <Pane name="people" title={`people ${d.members.length}`} className="full co">
        {d.members.map((u) => (
          <div key={u} className="co-line row wrap">
            <span className="fill">{people.get(u) ?? u}{u === d.lead_user_id && <> <span className="chip">lead</span></>}</span>
            {runs && <Button size="sm" disabled={act.busy} aria-label={`Remove ${people.get(u) ?? u}`} onClick={() => call("DELETE", `/departments/${id}/members/${encodeURIComponent(u)}`)}>Remove</Button>}
          </div>
        ))}
        {runs && outside.length > 0 && (
          <select aria-label="Add a person" value="" disabled={act.busy} onChange={(e) => call("PUT", `/departments/${id}/members/${encodeURIComponent(e.target.value)}`)}>
            <option value="">add a person…</option>
            {outside.map((m) => <option key={m.user_id} value={m.user_id}>{m.name}</option>)}
          </select>
        )}
      </Pane>
      <Pane name="agents" title={`agents ${agents.length}`} className="full co">
        {admin && <div className="tools"><Button onClick={() => setPopup("agent")}>New agent</Button></div>}
        {agents.length === 0 && <p className="muted">No agents. {admin ? "Create one here, or move" : "An admin creates one here, or moves"} one here from its page.</p>}
        {orgOrder(agents).map(({ agent: a, branch }) => (
          <div key={a.id} className="co-line">
            <span className="muted" aria-hidden="true">{branch}</span>
            <a href={href({ view: "agent", id: a.id })}>{a.name}</a>
            {a.id === d.lead_agent_id && <> <span className="chip">lead</span></>}
            {a.title && <span className="muted"> {a.title}</span>}
          </div>
        ))}
      </Pane>
      <DepartmentProjects projects={projects} />
      <Pane name="grants" title="secrets and connectors" className="full co"><Grants scope="department" id={id} /></Pane>
      {admin && <DepartmentCredential id={id} />}
      <Routines projects={projects} department={id} edit={runs} />
      {popup === "edit" && <DepartmentForm department={d} lead={admin} members={data.members} agents={data.agents} close={() => setPopup(null)} done={reload} />}
      {popup === "agent" && <NewAgent department={id} close={() => setPopup(null)} done={reload} />}
      {popup === "merge" && (
        <Confirm title={`merge ${d.name}`} yes="Merge" onClose={() => setPopup(null)}
          onYes={async () => { await co("POST", `/departments/${id}/merge`, { into }); toast(`${d.name} merged.`); gone(); }}>
          <p>Its agents, projects, routines, tasks, people and grants move to the department you pick; then {d.name} is deleted, with its budget and its Claude API key.</p>
          <Field label="Into">
            <select value={into} onChange={(e) => setInto(e.target.value)}>
              {others.map((x) => <option key={x.id} value={x.id}>{x.name}</option>)}
            </select>
          </Field>
        </Confirm>
      )}
      {popup === "delete" && (
        <Confirm title={`delete ${d.name}`} yes={`Delete ${d.name}`} onClose={() => setPopup(null)}
          onYes={async () => { await co("DELETE", `/departments/${id}`); toast(`${d.name} deleted.`); gone(); }}>
          <p>Only an empty department can be deleted. If it still has agents, projects, routines or tasks, merge it instead.</p>
        </Confirm>
      )}
    </>
  );
}
