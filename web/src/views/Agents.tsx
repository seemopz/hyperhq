import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { api, apiText, co, getLive, type Agent, type Department, type LiveRun, type Task, type Template } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { useHotkeys } from "../hotkeys";
import { Avatar, Button, Empty, ErrorLine, hasDraft, Key, Leader, Modal, Pane, Spinner, useAction, useDraft, useToast, when, useShell } from "./common";
import { AgentEditor, NAME, useJsonDraft, type Doc } from "./AgentEditor";
import { TemplateSources } from "./company/Templates";
import { agentState, newSeed } from "../bot";
import "./Agents.css";

interface Usage { key: string | null; name: string | null; tokens: number; cost_usd: number; runs: number }
interface Budget { scope: string; id: string; monthly_tokens: number; used: number }
interface Report { agents: Usage[]; budgets: Budget[] }
type Call = typeof co;

function thisMonth(): string {
  const d = new Date();
  return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
}
const usage = (call: Call) => (call("GET", `/usage?month=${thisMonth()}`) as Promise<Report>).catch(() => null);

/// Agents in org-chart order with their tree branches (├─ └─). Cycles in "reports to" and managers that
/// do not exist start a new root, so every agent shows exactly once.
export function orgOrder(agents: Agent[]): { agent: Agent; branch: string }[] {
  const out: { agent: Agent; branch: string }[] = [];
  const seen = new Set<string>();
  const names = new Set(agents.map((a) => a.name));
  const walk = (parent: string, prefix: string) => {
    const kids = agents.filter((a) => a.reports_to === parent && !seen.has(a.id));
    kids.forEach((a) => seen.add(a.id));
    kids.forEach((a, i) => {
      const last = i === kids.length - 1;
      out.push({ agent: a, branch: prefix + (last ? "└─ " : "├─ ") });
      walk(a.name, prefix + (last ? "   " : "│  "));
    });
  };
  const root = (a: Agent) => {
    seen.add(a.id);
    out.push({ agent: a, branch: "" });
    walk(a.name, "");
  };
  agents.filter((a) => !a.reports_to || !names.has(a.reports_to)).forEach((a) => !seen.has(a.id) && root(a));
  agents.forEach((a) => !seen.has(a.id) && root(a));
  return out;
}

/// "claude-sonnet-5-5" → "sonnet"; short names stay.
export const shortModel = (m: string) => m.replace(/^claude-/, "").replace(/-[\d-]+$/, "");
/// Block bar, decoration only: the percentage always goes next to it as text.
export const blocks = (pct: number, n: number) => {
  const f = Math.max(0, Math.min(n, Math.round((pct / 100) * n)));
  return "█".repeat(f) + "░".repeat(n - f);
};
export const tokens = (n: number) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${Math.round(n / 1e3)}k` : String(n));

/// Tokens this month against the agent's monthly budget; null percent without a budget.
export function spend(id: string, report: Report | null | undefined) {
  const u = report?.agents.find((x) => x.key === id);
  const b = report?.budgets.find((x) => x.scope === "agent" && x.id === id);
  return { tokens: b?.used ?? u?.tokens ?? 0, cost: u?.cost_usd ?? 0, runs: u?.runs ?? 0, limit: b?.monthly_tokens ?? null, pct: b ? Math.round((b.used / b.monthly_tokens) * 100) : null };
}

/// What the agent does right now: working, paused, or idle. `link`: to the task it works on, if the
/// reader may see it (not in the org rows, whose whole-row link would cover it).
function Now({ agent, live, link }: { agent: Agent; live: LiveRun[]; link?: boolean }) {
  const run = live.find((r) => r.agent_id === agent.id);
  if (run) {
    const what = run.kind === "chat" ? " in a chat" : "";
    return (
      <span className="sky">
        <Spinner /> {link && run.task_id ? <a href={href({ view: "task", id: run.task_id })}>working</a> : "working"}{what}
      </span>
    );
  }
  return agent.paused ? <span className="warn">‖ paused</span> : <span className="muted">○ idle</span>;
}

async function startChat(agent: string) {
  const c = await co("POST", "/chats", { agent_id: agent });
  location.hash = href({ view: "chat", id: c.id });
}

/// The org chart rows: name (whole-row link), status, task in progress (own link), model, tokens against the budget.
export function OrgRows(
  { agents, tasks, report, live, cursor, onPick }:
  { agents: Agent[]; tasks: Task[]; report: Report | null | undefined; live: LiveRun[]; cursor: string | null; onPick?: (id: string) => void },
) {
  const names = new Set(agents.map((a) => a.name));
  const doing = (id: string) => tasks.filter((t) => t.assignee_agent_id === id && t.status === "in_progress").sort((a, b) => b.updated_ms - a.updated_ms)[0];
  return (
    <div className="org" role="list" aria-label="Org chart">
      <div className="orow ohead" aria-hidden="true"><span>agent</span><span>status</span><span>task in progress</span><span>model</span><span className="obud">tokens / budget</span></div>
      {orgOrder(agents).map(({ agent: a, branch }) => {
        const s = spend(a.id, report);
        const t = doing(a.id);
        const use = s.pct === null ? `${tokens(s.tokens)} tokens this month, no budget` : `${tokens(s.tokens)} of ${tokens(s.limit!)} tokens this month`;
        return (
          <div key={a.id} className="orow" role="listitem" data-row={a.id} aria-current={a.id === cursor} onFocus={() => onPick?.(a.id)}>
            <span className="oname">
              <span className="opre" aria-hidden="true">{branch}</span>
              <Avatar name={a.name} agent size={21} />
              <a href={href({ view: "agent", id: a.id })}>{a.name}</a>
              {a.owner_user_id && <span className="chip">personal</span>}
              {a.reports_to && !names.has(a.reports_to) && <span className="muted">reports to {a.reports_to}</span>}
              {a.title && <span className="muted">{a.title}</span>}
            </span>
            <span className="ostat">
              <Now agent={a} live={live} />
            </span>
            <span className="otask">
              {t ? <a href={href({ view: "task", id: t.id })}><span className="dim">{t.title}</span></a> : <span className="muted">no task</span>}
            </span>
            <span className="omodel muted" title={a.model}>{shortModel(a.model)}</span>
            <span className="obud" title={use}>
              <span aria-hidden="true">
                {s.pct === null ? <span className="muted">no budget</span> : <><span className={s.pct >= 80 ? "ag-bar warn" : "ag-bar"}>{blocks(s.pct, 10)}</span> {s.pct}%</>}
              </span>
              <span className="sr">{use}</span>
            </span>
          </div>
        );
      })}
    </div>
  );
}

/// Agents as an org chart with a row cursor (j/k, enter, c), the template catalogue and the skill library.
export function Agents() {
  const call = co;
  const toast = useToast();
  const { data, error, reload } = usePoll(
    async () => {
      const [agents, tasks, report] = await Promise.all([
        call("GET", "/agents") as Promise<Agent[]>,
        (call("GET", "/tasks") as Promise<Task[]>).catch(() => [] as Task[]),
        usage(call),
      ]);
      return { agents, tasks, report };
    },
    30_000,
    [],
  );
  const live = usePoll(getLive, 5_000, []).data ?? [];
  const [adding, setAdding] = useState(false);
  const order = data ? orgOrder(data.agents).map((o) => o.agent) : [];
  // The cursor follows its agent; when the agent is gone, the one now at its place is selected.
  const [sel, setSel] = useState<{ id: string | null; i: number }>({ id: null, i: 0 });
  const found = order.findIndex((a) => a.id === sel.id);
  const index = found >= 0 ? found : Math.min(sel.i, order.length - 1);
  const cur = order[index] ?? null;
  const focusRow = useRef(false);
  useEffect(() => {
    if (!focusRow.current) return;
    focusRow.current = false;
    if (cur) document.querySelector<HTMLElement>(`[data-row="${CSS.escape(cur.id)}"] .oname a`)?.focus();
  });
  const pick = (i: number, focus: boolean) => {
    const a = order[i];
    if (!a) return;
    setSel({ id: a.id, i });
    focusRow.current = focus;
  };
  const act = useAction();
  useHotkeys([
    { key: "j/k", text: "move", status: true, run: (k) => pick(Math.max(0, Math.min(order.length - 1, index + (k === "j" ? 1 : -1))), true) },
    { key: "enter", text: "open", status: true, run: () => { if (cur) location.hash = href({ view: "agent", id: cur.id }); } },
    { key: "c", text: "chat", status: true, run: () => cur ? act.run(() => startChat(cur.id)) : toast("No agent selected.") },
    { key: "n", text: "new agent", status: true, run: () => setAdding(true) },
  ]);

  return (
    <>
      <Pane name="org" h1 title={`agents${data ? ` · ${data.agents.length}` : ""} · org chart`} className="grow flush">
        <div className="tools">
          <Button variant="primary" onClick={() => setAdding(true)}>[n] New agent</Button>
          <span className="fhint">j/k · <Key k="enter" /> · c chat · n new</span>
        </div>
        <ErrorLine error={error ?? act.error} />
        {data && data.agents.length === 0 ? <Empty title="No agents yet." hint="Create one, or start from a template." /> : data && (
          <div className="ag-scroll">
            <OrgRows agents={data.agents} tasks={data.tasks} report={data.report} live={live} cursor={cur?.id ?? null} onPick={(id) => setSel({ id, i: order.findIndex((a) => a.id === id) })} />
          </div>
        )}
        <p className="muted ag-note">Status is live; tokens and budgets are this month's.</p>
      </Pane>
      <div className="col side">
        <Templates />
        <Skills />
      </div>
      {adding && <NewAgent close={() => setAdding(false)} done={reload} />}
    </>
  );
}

const TEMPLATE = `---
name: new-agent
description: What this agent is for
model: sonnet
role: worker
---
You are …`;

/// Where a new agent starts unless another department is picked: the creator's own, else the oldest ("General").
export const defaultDepartment = (departments: Department[], own: string[]): string =>
  own.find((o) => departments.some((d) => d.id === o)) ?? [...departments].sort((a, b) => a.created_ms - b.created_ms)[0]?.id ?? "";

/// A create-agent request body with the picked department; none picked leaves the choice to the server.
export const inDepartment = <T extends object>(body: T, department: string) => ({ ...body, department_id: department || undefined });

/// The department select of the new-agent dialogs; a company with one department has nothing to pick.
export function DepartmentField({ departments, value, onChange }: { departments: Department[]; value: string; onChange: (id: string) => void }) {
  if (departments.length < 2) return null;
  return (
    <label>Department
      <select value={value} onChange={(e) => onChange(e.target.value)}>
        {departments.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
      </select>
    </label>
  );
}

/// The department to send and its select, for a new-agent dialog.
function useDepartment(preset?: string): [string, ReactNode] {
  const { own } = useShell();
  const departments = usePoll(() => co("GET", "/departments") as Promise<Department[]>, 0, []).data ?? [];
  const [picked, setPicked] = useState(preset ?? "");
  const value = picked || defaultDepartment(departments, own);
  return [value, <DepartmentField departments={departments} value={value} onChange={setPicked} />];
}

/// A name and a model are enough to start; everything else is set on the agent's page. Or a whole AGENT.md.
/// `department` presets the department select (the department's own page).
export function NewAgent({ department: preset, close, done }: { department?: string; close: () => void; done: () => unknown }) {
  const [department, departmentField] = useDepartment(preset);
  const [mode, setMode] = useState<"form" | "md">("form");
  const [name, setName] = useDraft(`new-agent-name`);
  const [model, setModel] = useDraft(`new-agent-model`, "sonnet");
  const [md, setMd] = useDraft(`new-agent-md`, TEMPLATE);
  const [tried, setTried] = useState(false);
  const act = useAction();
  const opened = (a: Agent) => {
    setName("");
    setModel("");
    setMd("");
    close();
    location.hash = href({ view: "agent", id: a.id });
  };
  if (mode === "md") {
    return (
      <Modal title="new agent from AGENT.md" onClose={close}>
        <form className="stack" onSubmit={(e) => { e.preventDefault(); act.run(async () => opened(await co("POST", "/agents/import", inDepartment({ agent_md: md }, department))), done); }}>
          <label>AGENT.md<textarea className="ag-code" rows={14} spellCheck={false} value={md} onChange={(e) => setMd(e.target.value)} autoFocus /></label>
          {departmentField}
          <ErrorLine error={act.error} />
          <div className="row wrap">
            <Button variant="primary" type="submit" disabled={act.busy}>Import</Button>
            <Button onClick={close}>Cancel</Button>
            <Button variant="ghost" onClick={() => setMode("form")}>Name and model instead</Button>
          </div>
        </form>
      </Modal>
    );
  }
  const bad = !NAME.test(name);
  return (
    <Modal title="new agent" onClose={close}>
      <form className="grid2" noValidate onSubmit={(e) => {
        e.preventDefault();
        setTried(true);
        if (!bad && model.trim()) act.run(async () => opened(await co("POST", "/agents", inDepartment({ name, model: model.trim(), prompt: "" }, department))), done);
      }}>
        <label>Name<input value={name} onChange={(e) => setName(e.target.value.toLowerCase())} placeholder="e.g. heimdall" autoComplete="off" spellCheck={false} autoFocus aria-invalid={tried && bad} />
          <span className="hint">a–z, 0–9 and “-”. People mention it as @{name || "name"}.</span>
          {tried && bad && <span className="error">Enter a name with a–z, 0–9 or “-”.</span>}
        </label>
        <label>Model<input list="new-agent-models" value={model} onChange={(e) => setModel(e.target.value)} autoComplete="off" aria-invalid={tried && !model.trim()} />
          <datalist id="new-agent-models"><option value="opus" /><option value="sonnet" /><option value="haiku" /></datalist>
        </label>
        {departmentField}
        <div className="full"><ErrorLine error={act.error} /></div>
        <div className="row wrap full">
          <Button variant="primary" type="submit" disabled={act.busy}>Create and set up</Button>
          <Button onClick={close}>Cancel</Button>
          <Button variant="ghost" onClick={() => setMode("md")}>Paste an AGENT.md instead</Button>
        </div>
      </form>
    </Modal>
  );
}

/// Agents from the company's template catalogue; personal ones only from templates approved for it.
function Templates() {
  const { data, error, reload } = usePoll(() => co("GET", "/templates") as Promise<Template[]>, 0, []);
  const [open, setOpen] = useState<Template | null>(null);
  const admin = useShell().role === "admin";
  return (
    <>
    <Pane name="templates" title={`from a template${data ? ` ${data.length}` : ""}`}>
      <ErrorLine error={error} />
      {data && data.length === 0 && <p className="muted">No templates yet. {admin ? "Add a template source below." : "An admin adds template sources on this page."}</p>}
      {data?.map((t) => (
        <div key={`${t.source_id}:${t.path}`} className="stack gap2 ag-line">
          <div className="row">
            <span className="fill">{t.name ?? t.path}<br /><span className="muted">{t.source} · {t.path}</span></span>
            <Button size="sm" onClick={() => setOpen(t)}>Create…</Button>
          </div>
          {t.description && <p className="ag-prose dim">{t.description}</p>}
          {t.personal && <span className="muted">People may use it for a personal agent.</span>}
        </div>
      ))}
      {open && <FromTemplate t={open} close={() => setOpen(null)} />}
    </Pane>
    {admin && <TemplateSources done={reload} />}
    </>
  );
}

function FromTemplate({ t, close }: { t: Template; close: () => void }) {
  const key = `${t.source_id}:${t.path}`;
  const [name, setName] = useDraft(`tpl-name:${key}`);
  const [personal, setPersonal] = useState(false);
  const [department, departmentField] = useDepartment();
  const act = useAction();
  const create = () => act.run(async () => {
    const a = (await co("POST", "/agents/from-template", inDepartment({ source_id: t.source_id, path: t.path, name: name.trim() || undefined, personal }, department))) as Agent;
    setName("");
    close();
    location.hash = href({ view: "agent", id: a.id });
  });
  return (
    <Modal title={`new agent from ${t.name ?? t.path}`} onClose={close} narrow>
      <form className="stack" onSubmit={(e) => { e.preventDefault(); create(); }}>
        <label>Name<input value={name} onChange={(e) => setName(e.target.value.toLowerCase())} placeholder={t.name ?? "e.g. heimdall"} autoComplete="off" spellCheck={false} autoFocus />
          <span className="hint">Empty takes the template's name. a–z, 0–9 and “-”.</span>
        </label>
        {departmentField}
        {t.personal && <label className="inline"><input type="checkbox" checked={personal} onChange={(e) => setPersonal(e.target.checked)} /> Personal agent, only for me</label>}
        <ErrorLine error={act.error} />
        <div className="row wrap">
          <Button variant="primary" type="submit" disabled={act.busy}>Create</Button>
          <Button onClick={close}>Cancel</Button>
        </div>
      </form>
    </Modal>
  );
}

const SKILL = `---
name: new-skill
description: What it does and when to use it.
---
Steps…`;

interface SkillEdit { name: string; md: string; other: Record<string, string>; existing: boolean }

/// The company's skill library; agents list the ones they use under skills: in their AGENT.md.
function Skills() {
  const call = co;
  const { data, error, reload } = usePoll(() => call("GET", "/skills") as Promise<{ name: string; description: string }[]>, 0, []);
  const [edit, setEdit] = useState<SkillEdit | null>(null);
  const act = useAction();
  const open = (name: string) =>
    act.run(async () => {
      const s = await call("GET", `/skills/${encodeURIComponent(name)}`);
      const { "SKILL.md": md, ...other } = s.files as Record<string, string>;
      setEdit({ name, md, other, existing: true });
    });
  return (
    <Pane name="skills" title={`skills${data ? ` ${data.length}` : ""}`}>
      <div className="row wrap">
        <p className="muted fill">Agents list them under <code>skills:</code> in AGENT.md.</p>
        <Button size="sm" onClick={() => setEdit({ name: "", md: SKILL, other: {}, existing: false })}>New skill</Button>
      </div>
      <ErrorLine error={error ?? act.error} />
      {data?.map((s) => (
        <div key={s.name} className="stack gap2 ag-line">
          <div className="row">
            <span className="vio fill">{s.name}</span>
            <Button size="sm" disabled={act.busy} onClick={() => open(s.name)}>Edit</Button>
          </div>
          {s.description && <span className="ag-prose dim">{s.description}</span>}
        </div>
      ))}
      <p className="muted">Import existing ones: <code>hyperhq admin skills-import</code></p>
      {edit && <SkillEditor edit={edit} close={() => setEdit(null)} done={reload} />}
    </Pane>
  );
}

/// SKILL.md in a popup. A new skill may not take a name in use: saving replaces a skill whole.
function SkillEditor({ edit, close, done }: { edit: SkillEdit; close: () => void; done: () => unknown }) {
  const [draft, setDraft] = useJsonDraft<{ name: string; md: string }>(`skill:${edit.existing ? edit.name : ""}`);
  const d = draft ?? { name: edit.name, md: edit.md };
  const act = useAction();
  const bad = !NAME.test(d.name);
  const save = () => act.run(
    () => co("PUT", `/skills/${encodeURIComponent(d.name)}${edit.existing ? "" : "?create=true"}`, { files: { ...edit.other, "SKILL.md": d.md } }),
    () => { setDraft(null); close(); return done(); },
  );
  return (
    <Modal title={edit.existing ? `skill ${edit.name}` : "new skill"} onClose={close}>
      <form className="stack" onSubmit={(e) => { e.preventDefault(); if (!bad) save(); }}>
        <label>Name<input value={d.name} readOnly={edit.existing} onChange={(e) => setDraft({ ...d, name: e.target.value.toLowerCase() })} autoComplete="off" spellCheck={false}
          aria-invalid={!edit.existing && !!d.name && bad} autoFocus={!edit.existing} />
          {!edit.existing && <span className="hint">a–z, 0–9 and “-”.</span>}
        </label>
        <label>SKILL.md<textarea className="ag-code" rows={12} spellCheck={false} value={d.md} onChange={(e) => setDraft({ ...d, md: e.target.value })} autoFocus={edit.existing} /></label>
        {Object.keys(edit.other).length > 0 && <p className="hint">Also: {Object.keys(edit.other).join(", ")}</p>}
        <ErrorLine error={act.error} />
        <div className="row wrap">
          <Button variant="primary" type="submit" disabled={act.busy || bad}>Save</Button>
          <Button onClick={close}>Cancel</Button>
          {draft && <Button variant="ghost" onClick={() => setDraft(null)}>Discard changes</Button>}
        </div>
      </form>
    </Modal>
  );
}

interface Revision { rev: number; actor_kind: string; actor_id: string; ts_ms: number }

const TABS = [["settings", "Settings"], ["md", "AGENT.md"], ["revisions", "Revisions"], ["memory", "Memory"]] as const;
type Tab = (typeof TABS)[number][0];

/// One agent: head with chat and pause, the activity of this month, and the tabs (settings, AGENT.md, revisions, memory).
export function AgentView({ id }: { id: string }) {
  const { role, refreshAgents } = useShell();
  const call = co;
  const toast = useToast();
  const { data, error, reload } = usePoll(
    async () => {
      // Revisions before the text: if one lands in between, the text is newer than the base and a
      // save fails safely instead of undoing it.
      const revisions = (await call("GET", `/agents/${id}/revisions`)) as Revision[];
      const [agent, md, doc, agents, memory, report, departments] = await Promise.all([
        call("GET", `/agents/${id}`) as Promise<Agent>,
        apiText(`/api/company/agents/${encodeURIComponent(id)}/agent.md`),
        call("GET", `/agents/${id}/doc`) as Promise<Doc>,
        call("GET", "/agents") as Promise<Agent[]>,
        call("GET", `/agents/${id}/memory`) as Promise<{ name: string; bytes: number }[]>,
        usage(call),
        call("GET", "/departments") as Promise<Department[]>,
      ]);
      return { agent, md, doc, agents, revisions, memory, report, departments };
    },
    0,
    [id],
  );
  const live = usePoll(getLive, 5_000, []).data ?? [];
  const [tab, setTab] = useDraft(`agent-tab:${id}`, "settings");
  const [, setDocDraft] = useJsonDraft<unknown>(`agent-doc:${id}`);
  const [, setMdDraft] = useJsonDraft<unknown>(`agent-md:${id}`);
  const act = useAction();
  const pause = () => {
    if (!data) return;
    const was = data.agent.paused;
    const set = (paused: boolean) => act.run(() => call("PATCH", `/agents/${id}`, { paused }), reload);
    set(!was).then((ok) => ok && toast(`${was ? "Resumed" : "Paused"} ${data.agent.name}.`, () => set(was)));
  };
  useHotkeys([
    { key: "c", text: "chat", status: true, run: () => act.run(() => startChat(id)) },
    { key: "p", text: data?.agent.paused ? "resume" : "pause", status: true, run: pause },
    { key: "esc", text: "agents", status: true, run: () => (location.hash = href({ view: "agents" })) },
  ]);
  const back = <a className="btn ghost ag-back" href={href({ view: "agents" })}><Key k="esc" /> ← agents</a>;
  if (!data) {
    return (
      <Pane name="main" h1 title="agent" className="full">
        {error ? <><ErrorLine error={error} /><div>{back}</div></> : <p className="muted">Loading…</p>}
      </Pane>
    );
  }
  const a = data.agent;
  const current = data.revisions[0]?.rev;
  const restore = (rev: number) => act.run(() => call("POST", `/agents/${id}/revisions/${rev}/restore`), async () => {
    setDocDraft(null);
    setMdDraft(null);
    await reload();
    toast(`Restored revision #${rev} as a new revision.`);
  });
  // A new avatar seed is an AGENT.md change like any other: a revision, and undo is one more.
  const reroll = () => {
    // Read at click time: the drafts are typed in the editor below, not in this component's state.
    if (hasDraft(`agent-doc:${id}`) || hasDraft(`agent-md:${id}`)) return toast("Save or discard your AGENT.md edits first.");
    const was = data.doc.front.avatar ?? null;
    const put = (avatar: string | null, base: number | undefined) =>
      act.run(() => call("PUT", `/agents/${id}/doc`, { front: { ...data.doc.front, avatar }, prompt: data.doc.prompt, base_revision: base }), async () => {
        await reload();
        refreshAgents();
      });
    put(newSeed(), current).then((ok) => ok && toast(`New avatar for ${a.name}.`, () => put(was, current === undefined ? undefined : current + 1)));
  };
  const shown: Tab = TABS.some(([k]) => k === tab) ? (tab as Tab) : "settings";
  return (
    <>
      <Pane name="main" title="agent" className="grow">
        <div className="row wrap ag-top">
          <div className="stack ag-face">
            <Avatar name={a.name} agent bot={a} status={agentState({ ...a, blocked: data.agents.find((x) => x.id === a.id)?.blocked }, live.some((r) => r.agent_id === a.id))} size={64} />
            <Button size="sm" variant="ghost" disabled={act.busy} onClick={reroll} title="Roll a new avatar">↻ reroll</Button>
          </div>
          <div className="stack ag-who">
            <h1>{a.name}</h1>
            <div className="row wrap">
              {a.title && <span className="chip">{a.title}</span>}
              <span className="chip vio">{a.model}</span>
              <span className="chip">effort {a.effort}</span>
              {a.owner_user_id && <span className="chip">personal</span>}
              <select aria-label="Department" value={a.department_id} disabled={act.busy || (role !== "admin" && !a.owner_user_id)}
                onChange={(e) => act.run(() => call("PATCH", `/agents/${id}`, { department_id: e.target.value }), reload)}>
                {data.departments.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
              </select>
            </div>
            {a.paused && !live.some((r) => r.agent_id === a.id)
              ? <p className="warn">‖ paused · takes no runs and no chats until you resume it</p>
              : <p><Now agent={a} live={live} link /></p>}
          </div>
          <div className="row wrap ag-acts">
            <Button variant="primary" disabled={act.busy} onClick={() => act.run(() => startChat(id))} data-guide="agent-chat">[c] Chat</Button>
            <Button disabled={act.busy} onClick={pause}>{a.paused ? "[p] Resume" : "[p] Pause"}</Button>
            {back}
          </div>
        </div>
        <ErrorLine error={act.error} />
        <Tabs value={shown} onChange={setTab} />
      </Pane>
      <div className="col side ag-side">
        <Activity agent={a} agents={data.agents} report={data.report} />
      </div>
      <div className="full ag-panel" role="tabpanel" id="agent-panel" aria-labelledby={`agent-tab-${shown}`}>
        {shown === "settings" && (
          // Keyed by revision: after a save or restore the form starts from the stored document.
          <AgentEditor key={current} agent={a} doc={data.doc} base={current} agents={data.agents} saved={reload} />
        )}
        {shown === "md" && <AgentMd key={current} id={id} md={data.md} base={current} saved={reload} />}
        {shown === "revisions" && (
          <Pane name="revisions" title={`revisions ${data.revisions.length}`} className="full">
            {data.revisions.map((r) => (
              <div key={r.rev} className="row wrap ag-line">
                <span className="vio">#{r.rev}</span>
                <span className="fill">{r.actor_kind} {r.actor_id.slice(0, 8)}</span>
                <span className="muted">{when(r.ts_ms)}</span>
                {r.rev === current ? <span className="chip vio">current</span> : (
                  <Button size="sm" disabled={act.busy} onClick={() => restore(r.rev)}>Restore</Button>
                )}
              </div>
            ))}
          </Pane>
        )}
        {shown === "memory" && <Memory id={id} files={data.memory} />}
      </div>
    </>
  );
}

/// Tabs with one tab stop; arrow keys, Home and End move between them.
function Tabs({ value, onChange }: { value: Tab; onChange: (t: Tab) => void }) {
  const at = TABS.findIndex(([k]) => k === value);
  const key = (e: KeyboardEvent<HTMLDivElement>) => {
    const n = TABS.length;
    const next = e.key === "ArrowRight" ? (at + 1) % n : e.key === "ArrowLeft" ? (at - 1 + n) % n : e.key === "Home" ? 0 : e.key === "End" ? n - 1 : -1;
    if (next < 0) return;
    e.preventDefault();
    onChange(TABS[next][0]);
    (e.currentTarget.children[next] as HTMLElement | undefined)?.focus();
  };
  return (
    <div className="tabs ag-tabs" role="tablist" aria-label="Agent" onKeyDown={key}>
      {TABS.map(([k, label]) => (
        <button key={k} type="button" role="tab" id={`agent-tab-${k}`} aria-controls="agent-panel" aria-selected={k === value} tabIndex={k === value ? 0 : -1} onClick={() => onChange(k)}>{label}</button>
      ))}
    </div>
  );
}

/// What the API knows about this month: runs, tokens against the budget, cost.
function Activity({ agent, agents, report }: { agent: Agent; agents: Agent[]; report: Report | null }) {
  const s = spend(agent.id, report);
  const boss = agent.reports_to ? agents.find((x) => x.name === agent.reports_to) : undefined;
  return (
    <Pane name="activity" title="activity · this month">
      <Leader label="runs">{s.runs}</Leader>
      <Leader label="tokens">{s.limit === null ? `${tokens(s.tokens)} · no budget` : `${tokens(s.tokens)} / ${tokens(s.limit)}`}</Leader>
      {s.pct !== null && (
        <div className={s.pct >= 80 ? "ag-bar warn" : "ag-bar"} role="progressbar" aria-valuenow={s.pct} aria-valuemin={0} aria-valuemax={100} aria-label="Token budget used">
          <span aria-hidden="true">{blocks(s.pct, 24)}</span> {s.pct}%
        </div>
      )}
      <Leader label="cost">${s.cost.toFixed(2)} <span className="muted">API equivalent</span></Leader>
      <Leader label="reports to">{boss ? <a className="vio" href={href({ view: "agent", id: boss.id })}>{boss.name}</a> : agent.reports_to ?? "nobody"}</Leader>
      <h3 className="muted">recent runs</h3>
      <p className="muted">Not available yet: the API has no list of runs per agent. Runs show on their task.</p>
    </Pane>
  );
}

/// The same document as text, for pasting or copying a whole agent; the draft keeps the revision it started from.
function AgentMd({ id, md, base, saved }: { id: string; md: string; base: number | undefined; saved: () => unknown }) {
  const [draft, setDraft] = useJsonDraft<{ text: string; base: number | undefined }>(`agent-md:${id}`);
  const act = useAction();
  const toast = useToast();
  const save = () => act.run(
    () => co("PUT", `/agents/${id}/agent.md`, { agent_md: draft!.text, base_revision: draft!.base }),
    async () => { setDraft(null); await saved(); toast("Saved as a new revision."); },
  );
  return (
    <Pane name="md" title="AGENT.md" className="full" onSubmit={save}>
      <p className="muted">The same document as text, for pasting or copying a whole agent.</p>
      <textarea aria-label="AGENT.md" className="ag-code" rows={22} spellCheck={false} value={draft?.text ?? md}
        onChange={(e) => setDraft({ text: e.target.value, base: draft ? draft.base : base })} />
      <ErrorLine error={act.error} />
      {(
        <div className="row wrap">
          <Button variant="primary" type="submit" disabled={act.busy || !draft}>Save as new revision</Button>
          {draft && <Button variant="ghost" onClick={() => setDraft(null)}>Discard</Button>}
        </div>
      )}
    </Pane>
  );
}

/// Files the agent keeps between runs; open one to read or edit it.
function Memory({ id, files }: { id: string; files: { name: string; bytes: number }[] }) {
  const [file, setFile] = useDraft(`agent-mem-file:${id}`);
  const [texts, setTexts] = useState<Record<string, string>>({});
  const act = useAction();
  const url = (name: string) => `/api/company/agents/${encodeURIComponent(id)}/memory/${encodeURIComponent(name)}`;
  useEffect(() => {
    if (file && texts[file] === undefined && files.some((f) => f.name === file)) act.run(async () => {
      const t = await apiText(url(file));
      setTexts((x) => ({ ...x, [file]: t }));
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [file]);
  if (!files.length) return <Pane name="memory" title="memory" className="full"><Empty title="The agent has written no memory yet." hint="Agents keep notes here between runs." /></Pane>;
  return (
    <Pane name="memory" title={`memory ${files.length}`} className="full">
      <div className="row wrap">
        {files.map((f) => <Button key={f.name} variant={f.name === file ? "primary" : "secondary"} aria-pressed={f.name === file} onClick={() => setFile(f.name)}>{f.name}</Button>)}
      </div>
      <ErrorLine error={act.error} />
      {!file ? <Empty title="No file open." hint="Pick a file to read or edit it." />
        : texts[file] === undefined ? <p className="muted">Loading…</p>
        : <MemoryFile key={file} id={id} name={file} text={texts[file]} url={url(file)} saved={(t) => setTexts((x) => ({ ...x, [file]: t }))} />}
    </Pane>
  );
}

function MemoryFile(
  { id, name, text, url, saved }:
  { id: string; name: string; text: string; url: string; saved: (t: string) => void },
) {
  const [draft, setDraft] = useJsonDraft<string>(`agent-mem:${id}:${name}`);
  const act = useAction();
  const toast = useToast();
  const value = draft ?? text;
  const save = () => act.run(() => api("PUT", url, { text: value }), () => { saved(value); setDraft(null); toast(`Saved ${name}.`); });
  return (
    <form className="stack" onSubmit={(e) => { e.preventDefault(); save(); }}>
      <textarea aria-label={name} className="ag-code" rows={12} spellCheck={false} value={value} onChange={(e) => setDraft(e.target.value)} />
      <ErrorLine error={act.error} />
      {(
        <div className="row wrap">
          <Button variant="primary" type="submit" disabled={act.busy || draft === null}>Save</Button>
          {draft !== null && <Button variant="ghost" onClick={() => setDraft(null)}>Discard</Button>}
        </div>
      )}
    </form>
  );
}
