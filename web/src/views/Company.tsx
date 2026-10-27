import { useState } from "react";
import { co } from "../api";
import { usePoll } from "../poll";
import { ErrorLine, useAction, when } from "./common";

interface Member { user_id: string; name: string; role: string }
interface Project { id: string; name: string; description: string; repo_url: string | null; folder: string | null }
interface Goal { id: string; title: string; parent_goal_id: string | null; status: string }
interface Secret { name: string; updated_ms: number; updated_by: string }
interface Key { id: string; name: string; scopes: string[]; created_ms: number; last_used_ms: number | null; revoked_ms: number | null }

/// Mission, goals, projects, members, secrets and service keys. Sections the caller may not see
/// show the API's "not allowed" instead of disappearing.
export function CompanyView({ slug }: { slug: string }) {
  const call = co(slug);
  const settle = <T,>(p: Promise<T>) => p.then((v) => ({ ok: v as T, err: null as string | null })).catch((e) => ({ ok: null as T | null, err: String(e.message ?? e) }));
  const { data, reload } = usePoll(
    async () => {
      const [mission, goals, projects, members, secrets, keys] = await Promise.all([
        settle(call("GET", "/mission") as Promise<{ text: string | null }>),
        settle(call("GET", "/goals") as Promise<Goal[]>),
        settle(call("GET", "/projects") as Promise<Project[]>),
        settle(call("GET", "/members") as Promise<Member[]>),
        settle(call("GET", "/secrets") as Promise<Secret[]>),
        settle(call("GET", "/service-keys") as Promise<Key[]>),
      ]);
      return { mission, goals, projects, members, secrets, keys };
    },
    0,
    [slug],
  );
  if (!data) return null;
  return (
    <section>
      <h2>Company</h2>
      <Mission slug={slug} text={data.mission.ok?.text ?? ""} error={data.mission.err} done={reload} />
      <h3>Goals</h3>
      <ErrorLine error={data.goals.err} />
      <ul>{data.goals.ok?.map((g) => <li key={g.id}>{g.title} <span className="muted small">{g.status}</span></li>)}</ul>
      <SimpleCreate label="New goal" field="title" onCreate={(title) => call("POST", "/goals", { title })} done={reload} />
      <h3>Projects</h3>
      <ErrorLine error={data.projects.err} />
      <ul>{data.projects.ok?.map((p) => <li key={p.id}>{p.name} <span className="muted small">{p.repo_url ?? p.folder ?? ""}</span></li>)}</ul>
      <SimpleCreate label="New project" field="name" onCreate={(name) => call("POST", "/projects", { name })} done={reload} />
      <h3>Members</h3>
      <ErrorLine error={data.members.err} />
      <ul>{data.members.ok?.map((m) => <li key={m.user_id}>{m.name} <span className="badge">{m.role}</span></li>)}</ul>
      <Secrets slug={slug} list={data.secrets.ok} error={data.secrets.err} done={reload} />
      <Keys slug={slug} list={data.keys.ok} error={data.keys.err} done={reload} />
    </section>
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
