import { useState } from "react";
import { api, co, type Agent, type Template } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { ErrorLine, useAction, when } from "./common";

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
      <a href={href({ view: "agent", slug, id: a.id })}>{a.name}</a>
      {a.title && <span className="muted"> — {a.title}</span>}
      {a.paused && <span className="badge">paused</span>}
      {a.owner_user_id && <span className="badge">personal</span>}
      {a.reports_to && !names.has(a.reports_to) && <span className="muted small"> (reports to {a.reports_to})</span>}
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
    </section>
  );
}

const TEMPLATE = `---
name: new-agent
description: What this agent is for
model: claude-sonnet-5-5
role: worker
---
You are …`;

function NewAgent({ slug, done }: { slug: string; done: () => void }) {
  const [md, setMd] = useState(TEMPLATE);
  const [open, setOpen] = useState(false);
  const act = useAction();
  if (!open) return <button onClick={() => setOpen(true)}>New agent</button>;
  return (
    <div className="card form">
      <label>AGENT.md<textarea className="code" rows={14} value={md} onChange={(e) => setMd(e.target.value)} /></label>
      <ErrorLine error={act.error} />
      <div className="row">
        <button onClick={() => act.run(() => co(slug)("POST", "/agents/import", { agent_md: md }), () => { setOpen(false); done(); })} disabled={act.busy}>Create</button>
        <button className="link" onClick={() => setOpen(false)}>Cancel</button>
      </div>
    </div>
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

interface Revision {
  rev: number;
  actor_kind: string;
  actor_id: string;
  ts_ms: number;
}

export function AgentView({ slug, id }: { slug: string; id: string }) {
  const call = co(slug);
  const path = `/api/companies/${encodeURIComponent(slug)}/agents/${encodeURIComponent(id)}`;
  const { data, error, reload } = usePoll(
    async () => {
      const [agent, md, revisions, memory] = await Promise.all([
        call("GET", `/agents/${id}`) as Promise<Agent>,
        fetch(`${path}/agent.md`, { credentials: "same-origin" }).then((r) => r.text()),
        call("GET", `/agents/${id}/revisions`) as Promise<Revision[]>,
        call("GET", `/agents/${id}/memory`) as Promise<{ name: string; bytes: number }[]>,
      ]);
      return { agent, md, revisions, memory };
    },
    0,
    [slug, id],
  );
  const [draft, setDraft] = useState<string | null>(null);
  const act = useAction();
  if (!data) return <ErrorLine error={error} />;
  const text = draft ?? data.md;
  const save = () => act.run(() => call("PUT", `/agents/${id}/agent.md`, { agent_md: text }), () => { setDraft(null); reload(); });
  return (
    <section>
      <p><a href={href({ view: "agents", slug })}>← Agents</a></p>
      <div className="row wrap">
        <h2>{data.agent.name}</h2>
        <span className="muted">{data.agent.model} · effort {data.agent.effort}</span>
        <span className="spacer" />
        <button onClick={() => act.run(async () => {
          const c = await call("POST", "/chats", { agent_id: id });
          location.hash = href({ view: "chat", slug, id: c.id });
        })}>Chat</button>
        <button onClick={() => act.run(() => call("PATCH", `/agents/${id}`, { paused: !data.agent.paused }), reload)}>
          {data.agent.paused ? "Resume" : "Pause"}
        </button>
      </div>
      <label>AGENT.md
        <textarea className="code" rows={18} value={text} onChange={(e) => setDraft(e.target.value)} />
      </label>
      <ErrorLine error={act.error} />
      <button onClick={save} disabled={act.busy || draft === null}>Save as new revision</button>
      <h3>Revisions</h3>
      <ol className="small">
        {data.revisions.map((r) => (
          <li key={r.rev}>
            #{r.rev} by {r.actor_kind} {r.actor_id.slice(0, 8)} · {when(r.ts_ms)}{" "}
            {r.rev !== data.revisions[0]?.rev && (
              <button className="link" onClick={() => act.run(() => call("POST", `/agents/${id}/revisions/${r.rev}/restore`), () => { setDraft(null); reload(); })}>restore</button>
            )}
          </li>
        ))}
      </ol>
      <h3>Memory</h3>
      {data.memory.length === 0 && <p className="muted">The agent has written no memory yet.</p>}
      <ul className="small">
        {data.memory.map((m) => (
          <li key={m.name}><MemoryFile slug={slug} id={id} name={m.name} /></li>
        ))}
      </ul>
    </section>
  );
}

function MemoryFile({ slug, id, name }: { slug: string; id: string; name: string }) {
  const [text, setText] = useState<string | null>(null);
  const act = useAction();
  const url = `/api/companies/${encodeURIComponent(slug)}/agents/${encodeURIComponent(id)}/memory/${encodeURIComponent(name)}`;
  if (text === null) return <button className="link" onClick={() => fetch(url, { credentials: "same-origin" }).then((r) => r.text()).then(setText)}>{name}</button>;
  return (
    <div className="form">
      <strong>{name}</strong>
      <textarea className="code" rows={8} value={text} onChange={(e) => setText(e.target.value)} />
      <ErrorLine error={act.error} />
      <button onClick={() => act.run(() => api("PUT", url, { text }))} disabled={act.busy}>Save</button>
    </div>
  );
}
