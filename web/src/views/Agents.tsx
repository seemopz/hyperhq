import { useState } from "react";
import { api, apiText, co, type Agent, type Template } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { Avatar, Button, Card, Empty, ErrorLine, Page, PageHeader, Row, Rows, Section, useAction, when } from "./common";
import { AgentEditor, type Doc } from "./AgentEditor";

/// Agents as an org chart: a tree by `reports_to` (spec §15: the org chart is edited here).
export function Agents({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(() => call("GET", "/agents") as Promise<Agent[]>, 0, [slug]);
  const [adding, setAdding] = useState<"form" | "md" | null>(null);
  const agents = data ?? [];
  const names = new Set(agents.map((a) => a.name));
  const roots = agents.filter((a) => !a.reports_to || !names.has(a.reports_to));
  const children = (name: string) => agents.filter((a) => a.reports_to === name);
  // A tree node with the Row look; Row itself is an <li> without room for the nested list.
  const node = (a: Agent, seen: Set<string>): React.ReactNode => (
    <li key={a.id}>
      <div className="row-item linked">
        <Avatar name={a.name} agent size={32} />
        <div className="row-text">
          <a href={href({ view: "agent", slug, id: a.id })} className="row-title">{a.name}</a>
          {a.title && <span className="meta">{a.title}</span>}
        </div>
        <div className="row-trail">
          {a.paused && <span className="badge b-waiting_human">paused</span>}
          {a.owner_user_id && <span className="badge">personal</span>}
          {a.reports_to && !names.has(a.reports_to) && <span className="meta">reports to {a.reports_to}</span>}
        </div>
      </div>
      {!seen.has(a.name) && children(a.name).length > 0 && (
        <ul>{children(a.name).map((c) => node(c, new Set([...seen, a.name])))}</ul>
      )}
    </li>
  );
  return (
    <Page kind="list">
      <PageHeader title="Agents" meta={data && `${agents.length} ${agents.length === 1 ? "agent" : "agents"}`}
        actions={<Button variant="primary" onClick={() => setAdding("form")}>New agent</Button>} />
      {adding && <NewAgent slug={slug} mode={adding} setMode={setAdding} done={reload} />}
      <ErrorLine error={error} />
      {data && agents.length === 0 && <Empty title="No agents yet." />}
      {roots.length > 0 && <ul className="tree">{roots.map((a) => node(a, new Set()))}</ul>}
      <FromTemplate slug={slug} done={reload} />
      <Skills slug={slug} />
    </Page>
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
function NewAgent(
  { slug, mode, setMode, done }:
  { slug: string; mode: "form" | "md"; setMode: (m: "form" | "md" | null) => void; done: () => void },
) {
  const [name, setName] = useState("");
  const [model, setModel] = useState("sonnet");
  const [md, setMd] = useState(TEMPLATE);
  const act = useAction();
  const opened = (a: Agent) => { location.hash = href({ view: "agent", slug, id: a.id }); };
  if (mode === "md") {
    return (
      <Card title="New agent">
        <label>AGENT.md<textarea className="code" rows={14} value={md} onChange={(e) => setMd(e.target.value)} /></label>
        <ErrorLine error={act.error} />
        <div className="row">
          <Button onClick={() => act.run(async () => opened(await co(slug)("POST", "/agents/import", { agent_md: md })), done)} disabled={act.busy}>Import</Button>
          <Button onClick={() => setMode(null)}>Cancel</Button>
        </div>
      </Card>
    );
  }
  return (
    <Card title="New agent" onSubmit={() => act.run(async () => opened(await co(slug)("POST", "/agents", { name, model, prompt: "" })), done)}>
      <div className="grid2">
        <label>Name<input value={name} onChange={(e) => setName(e.target.value.toLowerCase())} placeholder="e.g. heimdall" pattern="[a-z0-9-]+" required autoFocus /></label>
        <label>Model<input list="new-agent-models" value={model} onChange={(e) => setModel(e.target.value)} required />
          <datalist id="new-agent-models"><option value="opus" /><option value="sonnet" /><option value="haiku" /></datalist>
        </label>
      </div>
      <ErrorLine error={act.error} />
      <div className="row wrap">
        <Button variant="primary" type="submit" disabled={act.busy}>Create and set up</Button>
        <Button onClick={() => setMode(null)}>Cancel</Button>
        <span className="spacer" />
        <Button variant="ghost" size="sm" onClick={() => setMode("md")}>Paste an AGENT.md instead</Button>
      </div>
    </Card>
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
    <Section title="From a template">
      <ErrorLine error={act.error} />
      <Rows>
        {data.map((t) => (
          <Row key={key(t)} title={t.name ?? t.path} meta={<>{t.source} · {t.path}</>}
            trailing={<>
              <input aria-label={`Name for the agent from ${t.path}`} placeholder={t.name ?? "name"} value={names[key(t)] ?? ""} size={12}
                onChange={(e) => setNames({ ...names, [key(t)]: e.target.value })} />
              <Button size="sm" disabled={act.busy} onClick={() => create(t, false)}>Create</Button>
              {t.personal && <Button size="sm" disabled={act.busy} onClick={() => create(t, true)}>Create for me</Button>}
            </>}>
            {t.description && <span className="hint">{t.description}</span>}
          </Row>
        ))}
      </Rows>
    </Section>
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
    <Section title="Skills" actions={!edit && (
      <Button size="sm" onClick={() => setEdit({ name: "new-skill", md: SKILL, other: {}, existing: false })}>New skill</Button>
    )}>
      <p className="hint">Agents use the ones listed under <code>skills:</code> in their AGENT.md. Import existing ones with <code>hyperhq admin skills-import</code>.</p>
      <ErrorLine error={error ?? act.error} />
      {data && data.length > 0 && (
        <Rows>
          {data.map((s) => (
            <Row key={s.name} title={s.name} meta={s.description}
              trailing={<Button variant="ghost" size="sm" onClick={() => open(s.name)}>Edit</Button>} />
          ))}
        </Rows>
      )}
      {edit && (
        <Card title={edit.existing ? edit.name : "New skill"}>
          <label>Name <input value={edit.name} readOnly={edit.existing} onChange={(e) => setEdit({ ...edit, name: e.target.value })} /></label>
          <label>SKILL.md<textarea className="code" rows={12} value={edit.md} onChange={(e) => setEdit({ ...edit, md: e.target.value })} /></label>
          {Object.keys(edit.other).length > 0 && <p className="hint">Also: {Object.keys(edit.other).join(", ")}</p>}
          <div className="row">
            <Button variant="primary" disabled={act.busy} onClick={save}>Save</Button>
            <Button onClick={() => setEdit(null)}>Cancel</Button>
          </div>
        </Card>
      )}
    </Section>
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
    <Page kind="detail">
      <PageHeader
        back={{ href: href({ view: "agents", slug }), label: "Agents" }}
        leading={<Avatar name={data.agent.name} agent size={56} />}
        title={data.agent.name}
        meta={<>
          {data.agent.title && <span>{data.agent.title}</span>}
          <span className="badge">{data.agent.model}</span>
          <span className="badge">effort {data.agent.effort}</span>
          {data.agent.paused && <span className="badge b-waiting_human">paused</span>}
        </>}
        actions={<>
          <Button variant="primary" disabled={act.busy} onClick={() => act.run(async () => {
            const c = await call("POST", "/chats", { agent_id: id });
            location.hash = href({ view: "chat", slug, id: c.id });
          })}>Chat</Button>
          <Button disabled={act.busy} onClick={() => act.run(() => call("PATCH", `/agents/${id}`, { paused: !data.agent.paused }), reload)}>
            {data.agent.paused ? "Resume" : "Pause"}
          </Button>
        </>}
      />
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
        <div className="form">
          <p className="hint">The same document as text, for pasting or copying a whole agent.</p>
          <textarea aria-label="AGENT.md" className="code" rows={22} value={text} onChange={(e) => edit(e.target.value)} />
          <ErrorLine error={act.error} />
          <Button variant="primary" onClick={save} disabled={act.busy || draft === null}>Save as new revision</Button>
        </div>
      )}
      {tab === "revisions" && (
        <Rows>
          {data.revisions.map((r) => (
            <Row key={r.rev} leading={<span className="badge">#{r.rev}</span>} title={`${r.actor_kind} ${r.actor_id.slice(0, 8)}`} meta={when(r.ts_ms)}
              trailing={r.rev === data.revisions[0]?.rev ? <span className="meta">current</span> : (
                <Button variant="ghost" size="sm" disabled={act.busy} onClick={() => act.run(() => call("POST", `/agents/${id}/revisions/${r.rev}/restore`), () => { setDraft(null); return reload(); })}>Restore</Button>
              )} />
          ))}
        </Rows>
      )}
      {tab === "memory" && (
        data.memory.length === 0 ? <Empty title="The agent has written no memory yet." /> : (
          <Rows>
            {data.memory.map((m) => (
              <li key={m.name}><MemoryFile slug={slug} id={id} name={m.name} /></li>
            ))}
          </Rows>
        )
      )}
      {tab !== "md" && <ErrorLine error={act.error} />}
    </Page>
  );
}

function MemoryFile({ slug, id, name }: { slug: string; id: string; name: string }) {
  const [text, setText] = useState<string | null>(null);
  const act = useAction();
  const url = `/api/companies/${encodeURIComponent(slug)}/agents/${encodeURIComponent(id)}/memory/${encodeURIComponent(name)}`;
  if (text === null) {
    return (
      <>
        <Button variant="ghost" size="sm" disabled={act.busy} onClick={() => act.run(async () => setText(await apiText(url)))}>{name}</Button>
        <ErrorLine error={act.error} />
      </>
    );
  }
  return (
    <Card title={name}>
      <textarea aria-label={name} className="code" rows={8} value={text} onChange={(e) => setText(e.target.value)} />
      <ErrorLine error={act.error} />
      <Button variant="primary" onClick={() => act.run(() => api("PUT", url, { text }))} disabled={act.busy}>Save</Button>
    </Card>
  );
}
