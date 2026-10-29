import { useState } from "react";
import { api, apiText, co, type Agent, type Template } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { Avatar, ErrorLine, useAction, when } from "./common";
import { AgentEditor, type Doc } from "./AgentEditor";

/// Agents as an org chart: a tree by `reports_to` (spec §15: the org chart is edited here).
export function Agents({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(() => call("GET", "/agents") as Promise<Agent[]>, 0, [slug]);
  const agents = data ?? [];
  const names = new Set(agents.map((a) => a.name));
  const roots = agents.filter((a) => !a.reports_to || !names.has(a.reports_to));
  const children = (name: string) => agents.filter((a) => a.reports_to === name);
  const node = (a: Agent, seen: Set<string>): React.ReactNode => (
    <li key={a.id}>
      <div className="agent-row">
        <Avatar name={a.name} agent size={32} />
        <a href={href({ view: "agent", slug, id: a.id })}>{a.name}</a>
        {a.title && <span className="muted">{a.title}</span>}
        <span className="spacer" />
        {a.paused && <span className="badge b-waiting_human">paused</span>}
        {a.owner_user_id && <span className="badge">personal</span>}
        {a.reports_to && !names.has(a.reports_to) && <span className="muted small">reports to {a.reports_to}</span>}
      </div>
      {!seen.has(a.name) && children(a.name).length > 0 && (
        <ul>{children(a.name).map((c) => node(c, new Set([...seen, a.name])))}</ul>
      )}
    </li>
  );
  return (
    <section>
      <h2>Agents</h2>
      <ErrorLine error={error} />
      {data && agents.length === 0 && <p className="muted">No agents yet.</p>}
      <ul className="tree">{roots.map((a) => node(a, new Set()))}</ul>
      <div className="row wrap">
        <NewAgent slug={slug} done={reload} />
      </div>
      <FromTemplate slug={slug} done={reload} />
      <Skills slug={slug} />
    </section>
  );
}

const TEMPLATE = `---
name: new-agent
description: What this agent is for
model: sonnet
role: worker
---
You are …`;

/// A name and a model are enough to start; everything else is set on the agent's page.
function NewAgent({ slug, done }: { slug: string; done: () => void }) {
  const [open, setOpen] = useState<"form" | "md" | null>(null);
  const [name, setName] = useState("");
  const [model, setModel] = useState("sonnet");
  const [md, setMd] = useState(TEMPLATE);
  const act = useAction();
  const opened = (a: Agent) => { location.hash = href({ view: "agent", slug, id: a.id }); };
  if (!open) return <button onClick={() => setOpen("form")}>New agent</button>;
  if (open === "md") {
    return (
      <div className="card form">
        <label>AGENT.md<textarea className="code" rows={14} value={md} onChange={(e) => setMd(e.target.value)} /></label>
        <ErrorLine error={act.error} />
        <div className="row">
          <button onClick={() => act.run(async () => opened(await co(slug)("POST", "/agents/import", { agent_md: md })), done)} disabled={act.busy}>Import</button>
          <button className="link" onClick={() => setOpen(null)}>Cancel</button>
        </div>
      </div>
    );
  }
  return (
    <form className="card form" onSubmit={(e) => {
      e.preventDefault();
      act.run(async () => opened(await co(slug)("POST", "/agents", { name, model, prompt: "" })), done);
    }}>
      <div className="grid2">
        <label>Name<input value={name} onChange={(e) => setName(e.target.value.toLowerCase())} placeholder="e.g. heimdall" pattern="[a-z0-9-]+" required autoFocus /></label>
        <label>Model<input list="new-agent-models" value={model} onChange={(e) => setModel(e.target.value)} required />
          <datalist id="new-agent-models"><option value="opus" /><option value="sonnet" /><option value="haiku" /></datalist>
        </label>
      </div>
      <ErrorLine error={act.error} />
      <div className="row">
        <button type="submit" disabled={act.busy}>Create and set up</button>
        <button type="button" className="link" onClick={() => setOpen("md")}>Paste an AGENT.md instead</button>
        <span className="spacer" />
        <button type="button" className="link" onClick={() => setOpen(null)}>Cancel</button>
      </div>
    </form>
  );
}

/// Agents from the company's template catalogue (spec §11); personal ones from approved templates.
function FromTemplate({ slug, done }: { slug: string; done: () => void }) {
  const { data, error } = usePoll(() => co(slug)("GET", "/templates") as Promise<Template[]>, 0, [slug]);
  const [names, setNames] = useState<Record<string, string>>({});
  const act = useAction();
  if (!data || data.length === 0) return <ErrorLine error={error} />;
  const key = (t: Template) => `${t.source_id}:${t.path}`;
  const create = (t: Template, personal: boolean) =>
    act.run(
      () => co(slug)("POST", "/agents/from-template", { source_id: t.source_id, path: t.path, name: names[key(t)] || undefined, personal }),
      done,
    );
  return (
    <>
      <h3>From a template</h3>
      <ErrorLine error={act.error} />
      <ul className="list">
        {data.map((t) => (
          <li key={key(t)} className="row wrap">
            <span><strong>{t.name ?? t.path}</strong> <span className="muted small">{t.source} · {t.path}</span></span>
            {t.description && <span className="muted small">{t.description}</span>}
            <span className="spacer" />
            <input aria-label={`Name for the agent from ${t.path}`} placeholder={t.name ?? "name"} value={names[key(t)] ?? ""} size={12}
              onChange={(e) => setNames({ ...names, [key(t)]: e.target.value })} />
            <button disabled={act.busy} onClick={() => create(t, false)}>Create</button>
            {t.personal && <button disabled={act.busy} onClick={() => create(t, true)}>Create for me</button>}
          </li>
        ))}
      </ul>
    </>
  );
}

const SKILL = `---
name: new-skill
description: What it does and when to use it.
---
Steps…`;

/// The company's skill library (spec §9); agents list the ones they use under skills: in their AGENT.md.
function Skills({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(() => call("GET", "/skills") as Promise<{ name: string; description: string }[]>, 0, [slug]);
  // `existing`: opened from the list. A new one may not take a name in use: saving replaces a skill whole.
  const [edit, setEdit] = useState<{ name: string; md: string; other: Record<string, string>; existing: boolean } | null>(null);
  const act = useAction();
  const open = (name: string) =>
    act.run(async () => {
      const s = await call("GET", `/skills/${name}`);
      const { "SKILL.md": md, ...other } = s.files as Record<string, string>;
      setEdit({ name, md, other, existing: true });
    });
  const save = () =>
    act.run(
      () => call("PUT", `/skills/${edit!.name}${edit!.existing ? "" : "?create=true"}`, { files: { ...edit!.other, "SKILL.md": edit!.md } }),
      () => { setEdit(null); return reload(); },
    );
  return (
    <>
      <h3>Skills</h3>
      <p className="muted small">Agents use the ones listed under <code>skills:</code> in their AGENT.md. Import existing ones with <code>guildhq admin skills-import</code>.</p>
      <ErrorLine error={error ?? act.error} />
      <ul className="list">
        {data?.map((s) => (
          <li key={s.name} className="row wrap">
            <button className="link" onClick={() => open(s.name)}>{s.name}</button>
            <span className="muted small">{s.description}</span>
          </li>
        ))}
      </ul>
      {edit ? (
        <div className="card form">
          <label>Name <input value={edit.name} readOnly={edit.existing} onChange={(e) => setEdit({ ...edit, name: e.target.value })} /></label>
          <label>SKILL.md<textarea className="code" rows={12} value={edit.md} onChange={(e) => setEdit({ ...edit, md: e.target.value })} /></label>
          {Object.keys(edit.other).length > 0 && <p className="muted small">Also: {Object.keys(edit.other).join(", ")}</p>}
          <div className="row">
            <button disabled={act.busy} onClick={save}>Save</button>
            <button className="link" onClick={() => setEdit(null)}>Cancel</button>
          </div>
        </div>
      ) : (
        <button onClick={() => setEdit({ name: "new-skill", md: SKILL, other: {}, existing: false })}>New skill</button>
      )}
    </>
  );
}

interface Revision {
  rev: number;
  actor_kind: string;
  actor_id: string;
  ts_ms: number;
}

const TABS = [["settings", "Settings"], ["md", "AGENT.md"], ["revisions", "Revisions"], ["memory", "Memory"]] as const;

export function AgentView({ slug, id }: { slug: string; id: string }) {
  const call = co(slug);
  const path = `/api/companies/${encodeURIComponent(slug)}/agents/${encodeURIComponent(id)}`;
  const { data, error, reload } = usePoll(
    async () => {
      // Revisions before the text: if one lands in between, the text is newer than the base and a
      // save fails safely instead of undoing it.
      const revisions = (await call("GET", `/agents/${id}/revisions`)) as Revision[];
      const [agent, md, doc, agents, memory] = await Promise.all([
        call("GET", `/agents/${id}`) as Promise<Agent>,
        apiText(`${path}/agent.md`),
        call("GET", `/agents/${id}/doc`) as Promise<Doc>,
        call("GET", "/agents") as Promise<Agent[]>,
        call("GET", `/agents/${id}/memory`) as Promise<{ name: string; bytes: number }[]>,
      ]);
      return { agent, md, doc, agents, revisions, memory };
    },
    0,
    [slug, id],
  );
  const [tab, setTab] = useState<(typeof TABS)[number][0]>("settings");
  const [draft, setDraft] = useState<string | null>(null);
  // The revision the draft started from; a newer one (an applied suggestion, say) makes the save fail.
  const [base, setBase] = useState<number | undefined>();
  const act = useAction();
  if (!data) return <ErrorLine error={error} />;
  const text = draft ?? data.md;
  const edit = (v: string) => {
    if (draft === null) setBase(data.revisions[0]?.rev);
    setDraft(v);
  };
  const save = () => act.run(
    () => call("PUT", `/agents/${id}/agent.md`, { agent_md: text, base_revision: base }),
    () => { setDraft(null); return reload(); },
  );
  return (
    <section>
      <p><a className="back" href={href({ view: "agents", slug })}>← Agents</a></p>
      <div className="agent-head">
        <Avatar name={data.agent.name} agent size={56} />
        <div>
          <h2>{data.agent.name}</h2>
          <div className="row wrap">
            {data.agent.title && <span className="muted">{data.agent.title}</span>}
            <span className="badge">{data.agent.model}</span>
            <span className="badge">effort {data.agent.effort}</span>
            {data.agent.paused && <span className="badge b-waiting_human">paused</span>}
          </div>
        </div>
        <span className="spacer" />
        <button disabled={act.busy} onClick={() => act.run(async () => {
          const c = await call("POST", "/chats", { agent_id: id });
          location.hash = href({ view: "chat", slug, id: c.id });
        })}>Chat</button>
        <button className="ghost" disabled={act.busy} onClick={() => act.run(() => call("PATCH", `/agents/${id}`, { paused: !data.agent.paused }), reload)}>
          {data.agent.paused ? "Resume" : "Pause"}
        </button>
      </div>
      <nav className="tabs" role="tablist" aria-label="Agent">
        {TABS.map(([key, label]) => (
          <button key={key} role="tab" aria-selected={tab === key} onClick={() => setTab(key)}>{label}</button>
        ))}
      </nav>
      {tab === "settings" && (
        // Keyed by revision: after a save or restore the form starts from the stored document.
        <AgentEditor key={data.revisions[0]?.rev} slug={slug} agent={data.agent} doc={data.doc} base={data.revisions[0]?.rev} agents={data.agents} saved={reload} />
      )}
      {tab === "md" && (
        <>
          <p className="muted small">The same document as text, for pasting or copying a whole agent.</p>
          <textarea aria-label="AGENT.md" className="code" rows={22} value={text} onChange={(e) => edit(e.target.value)} />
          <ErrorLine error={act.error} />
          <button onClick={save} disabled={act.busy || draft === null}>Save as new revision</button>
        </>
      )}
      {tab === "revisions" && (
        <ol className="list">
          {data.revisions.map((r) => (
            <li key={r.rev} className="row wrap">
              <span className="badge">#{r.rev}</span>
              <span className="muted small">{r.actor_kind} {r.actor_id.slice(0, 8)} · {when(r.ts_ms)}</span>
              <span className="spacer" />
              {r.rev === data.revisions[0]?.rev ? <span className="muted small">current</span> : (
                <button className="link" disabled={act.busy} onClick={() => act.run(() => call("POST", `/agents/${id}/revisions/${r.rev}/restore`), () => { setDraft(null); return reload(); })}>restore</button>
              )}
            </li>
          ))}
        </ol>
      )}
      {tab === "memory" && (
        <>
          {data.memory.length === 0 && <p className="muted">The agent has written no memory yet.</p>}
          <ul className="list">
            {data.memory.map((m) => (
              <li key={m.name}><MemoryFile slug={slug} id={id} name={m.name} /></li>
            ))}
          </ul>
        </>
      )}
      {tab !== "md" && <ErrorLine error={act.error} />}
    </section>
  );
}

function MemoryFile({ slug, id, name }: { slug: string; id: string; name: string }) {
  const [text, setText] = useState<string | null>(null);
  const act = useAction();
  const url = `/api/companies/${encodeURIComponent(slug)}/agents/${encodeURIComponent(id)}/memory/${encodeURIComponent(name)}`;
  if (text === null) {
    return (
      <>
        <button className="link" disabled={act.busy} onClick={() => act.run(async () => setText(await apiText(url)))}>{name}</button>
        <ErrorLine error={act.error} />
      </>
    );
  }
  return (
    <div className="form">
      <strong>{name}</strong>
      <textarea aria-label={name} className="code" rows={8} value={text} onChange={(e) => setText(e.target.value)} />
      <ErrorLine error={act.error} />
      <button onClick={() => act.run(() => api("PUT", url, { text }))} disabled={act.busy}>Save</button>
    </div>
  );
}
