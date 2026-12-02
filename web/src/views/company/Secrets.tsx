import { useState } from "react";
import { co, type Agent, type Department } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { usePoll } from "../../poll";
import { Button, Empty, ErrorLine, Field, Modal, Pane, useAction, useToast, when } from "../common";
import { grantable, lossText, missingSecrets, recipients, secretUsers, settle, targets, type Connector, type Gate, type Grant, type Key, type Recipient, type Secret } from "./model";
import { Confirm, FormActions, NotAllowed } from "./parts";
import "../Agents.css";

const SCOPES: [string, string][] = [
  ["tasks:read", "read tasks and comments"],
  ["tasks:write", "create and update tasks"],
  ["comments:write", "post comments"],
  ["agents:read", "read agents and their status"],
  ["runs:read", "read runs and their logs"],
];

/// Secrets for agents and service keys for other programs: values go in and never come out. Company admins.
export function SecretsView() {
  const call = co;
  const { data, reload } = usePoll(
    async () => {
      const [secrets, keys, connectors, gates, grants, departments, agents] = await Promise.all([
        settle(call("GET", "/secrets") as Promise<Secret[]>),
        settle(call("GET", "/service-keys") as Promise<Key[]>),
        settle(call("GET", "/connectors") as Promise<Connector[]>),
        settle(call("GET", "/gates") as Promise<Gate[]>),
        settle(call("GET", "/grants") as Promise<Grant[]>),
        settle(call("GET", "/departments") as Promise<Department[]>),
        settle(call("GET", "/agents") as Promise<Agent[]>),
      ]);
      // Without all three nobody can say who has a secret: better unknown than "nobody".
      const given = grants.ok && departments.ok && agents.ok ? { grants: grants.ok, all: targets(departments.ok, agents.ok) } : null;
      return { secrets, keys, connectors: connectors.ok ?? [], gates: gates.ok ?? [], given, givenErr: grants.err ?? departments.err ?? agents.err };
    },
    0,
    [],
  );
  const [secretForm, setSecretForm] = useState<{ name: string; replace: boolean } | null>(null);
  const [keyForm, setKeyForm] = useState(false);
  const may = (s: { err: string | null } | undefined) => !!s && s.err !== "not allowed";
  useHotkeys([
    ...(may(data?.secrets) ? [{ key: "n", text: "new secret", status: true, run: () => setSecretForm({ name: "", replace: false }) }] : []),
    ...(may(data?.keys) ? [{ key: "K", text: "new service key", status: true, run: () => setKeyForm(true) }] : []),
  ]);
  if (!data) return null;
  const reach = (name: string) => [
    ...(data.given ? recipients(data.given.grants, name, data.given.all).map((r) => r.label) : []),
    ...secretUsers(name, data.connectors, data.gates),
  ];
  return (
    <>
      <Pane name="secrets" h1 className="half co flush" title={<>secrets <span className="co-sub">· for agents</span></>}>
        {data.secrets.err === "not allowed" ? <div className="co-line"><NotAllowed what="Secrets" /></div> : (
          <Secrets list={data.secrets.ok} error={data.secrets.err ?? data.givenErr} connectors={data.connectors} gates={data.gates} given={data.given}
            open={(name, replace) => setSecretForm({ name, replace })} done={reload} />
        )}
      </Pane>
      <Pane name="keys" className="half co flush" title="service keys">
        {data.keys.err === "not allowed" ? <div className="co-line"><NotAllowed what="Service keys" /></div> : (
          <Keys list={data.keys.ok} error={data.keys.err} open={() => setKeyForm(true)} done={reload} />
        )}
      </Pane>
      {secretForm && <SecretForm {...secretForm} users={reach(secretForm.name)} close={() => setSecretForm(null)} done={reload} />}
      {keyForm && <KeyForm close={() => setKeyForm(false)} done={reload} />}
    </>
  );
}

function Secrets(
  { list, error, connectors, gates, given, open, done }:
  { list: Secret[] | null; error: string | null; connectors: Connector[]; gates: Gate[]; given: { grants: Grant[]; all: Recipient[] } | null; open: (name: string, replace: boolean) => void; done: () => unknown },
) {
  const [deleting, setDeleting] = useState<Secret | null>(null);
  const toast = useToast();
  const act = useAction();
  const grant = (method: string, scope: string, id: string, name: string) =>
    act.run(() => co(method, `/grants/${scope}/${encodeURIComponent(id)}/secret/${encodeURIComponent(name)}`), done);
  const used = (n: string) => {
    const u = secretUsers(n, connectors, gates);
    return u.length ? `used by ${u.join(", ")}` : "not used by a connector or gate";
  };
  const missing = missingSecrets(list ?? [], connectors, gates);
  return (
    <>
      <div className="tools">
        <Button variant="primary" onClick={() => open("", false)}>[n] New secret</Button>
      </div>
      <p className="muted co-line">
        Values go in and never come out. Give a secret to everyone, a department or an agent; it arrives with the next run.
        A department's secrets reach its agents only in its tasks, not in chats; personal agents get only what is given to them directly.
        A connector brings the secrets it refers to. Claude credentials are set under Claude access.
      </p>
      <ErrorLine error={error ?? act.error} />
      {missing.map((n) => (
        <div key={`missing:${n}`} className="co-line row wrap">
          <span className="fill stack gap2">
            <code className="warn break">{n}</code>
            <span><span className="warn">not set</span><span className="muted"> · needed by {secretUsers(n, connectors, gates).join(", ")}</span></span>
          </span>
          <Button variant="primary" size="sm" onClick={() => open(n, false)} aria-label={`Set ${n}`}>Set</Button>
        </div>
      ))}
      {list?.length === 0 && missing.length === 0 && <Empty title="No secrets yet." hint="Press n to add one." />}
      {list?.map((s) => {
        const to = given ? recipients(given.grants, s.name, given.all) : [];
        const free = given && grantable(s.name, gates) ? given.all.filter((t) => !to.some((r) => r.scope === t.scope && r.scope_id === t.scope_id)) : [];
        return (
          <div key={s.name} className="co-line row wrap">
            <span className="fill stack gap2">
              <code className="vio break">{s.name}</code>
              <span className="muted">updated {when(s.updated_ms)} · {s.name.startsWith("HOST_KEY_") ? "a remote host's key, made with the host under Remote hosts" : used(s.name)}</span>
              {given && (to.length > 0 || free.length > 0) && (
                <span className="row wrap" role="group" aria-label={`Who gets ${s.name}`}>
                  <span className="muted">{to.length ? "given to" : "given to nobody"}</span>
                  {to.map((r) => (
                    <span key={`${r.scope}/${r.scope_id}`} className="chip vio">
                      {r.label}
                      <button type="button" className="ag-x" disabled={act.busy} aria-label={`Remove ${r.label} from ${s.name}`} onClick={() => grant("DELETE", r.scope, r.scope_id, s.name)}>×</button>
                    </span>
                  ))}
                  {free.length > 0 && (
                    <select aria-label={`Give ${s.name} to`} value="" disabled={act.busy}
                      onChange={(e) => { const t = free[Number(e.target.value)]; grant("PUT", t.scope, t.scope_id, s.name); }}>
                      <option value="">give to…</option>
                      {free.map((t, i) => <option key={`${t.scope}/${t.scope_id}`} value={i}>{t.scope === "department" ? `department ${t.label}` : t.label}</option>)}
                    </select>
                  )}
                </span>
              )}
            </span>
            {!s.name.startsWith("HOST_KEY_") && (
              <span className="row co-acts">
                <Button size="sm" onClick={() => open(s.name, true)} aria-label={`Replace ${s.name}`}>Replace</Button>
                <Button variant="danger" size="sm" onClick={() => setDeleting(s)} aria-label={`Delete ${s.name}`}>Delete</Button>
              </span>
            )}
          </div>
        );
      })}
      {deleting && (
        <Confirm title={`delete ${deleting.name}`} yes={`Delete ${deleting.name}`} onClose={() => setDeleting(null)}
          onYes={async () => { await co("DELETE", `/secrets/${encodeURIComponent(deleting.name)}`); await done(); toast(`Secret ${deleting.name} deleted.`); }}>
          <p><code className="vio">{deleting.name}</code>: {lossText(given && recipients(given.grants, deleting.name, given.all).map((r) => r.label), secretUsers(deleting.name, connectors, gates))} The value cannot be brought back.</p>
        </Confirm>
      )}
    </>
  );
}

function SecretForm(
  { name: initial, replace, users, close, done }:
  { name: string; replace: boolean; users: string[]; close: () => void; done: () => unknown },
) {
  const [name, setName] = useState(initial);
  const [value, setValue] = useState("");
  const act = useAction();
  const toast = useToast();
  return (
    <Modal title={replace ? `replace ${initial}` : "new secret"} onClose={close} narrow>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(() => co("PUT", `/secrets/${encodeURIComponent(name.trim())}`, { value }), async () => { await done(); toast(`Secret ${name.trim()} ${replace ? "replaced" : "set"}.`); close(); });
      }}>
        {replace
          ? <p>Replace the value of <code className="vio">{initial}</code>. {users.length ? `It reaches ${users.join(", ")}; they get the new value with their next run.` : "Whoever is given it later gets the new value."}</p>
          : (
            <Field label="Name" hint="Connectors refer to it as secret:name. A new secret reaches no agent until you give it to someone.">
              <input value={name} onChange={(e) => setName(e.target.value)} placeholder="e.g. GITHUB_TOKEN" required autoComplete="off" spellCheck={false} autoFocus={!initial} />
            </Field>
          )}
        <Field label="Value" hint="Stored encrypted. It is never shown again, not even to admins.">
          <input type="password" value={value} onChange={(e) => setValue(e.target.value)} required autoComplete="new-password" autoFocus={replace || !!initial} />
        </Field>
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save={replace ? "Replace value" : "Set secret"} close={close} />
      </form>
    </Modal>
  );
}

function Keys({ list, error, open, done }: { list: Key[] | null; error: string | null; open: () => void; done: () => unknown }) {
  const [revoking, setRevoking] = useState<Key | null>(null);
  const toast = useToast();
  return (
    <>
      <div className="tools">
        <Button variant="primary" onClick={open}>[K] New key</Button>
      </div>
      <p className="muted co-line">Keys let outside tools (scripts, Deck sync, alerting) call the HyperHQ API. A key can do only what its scopes allow.</p>
      <ErrorLine error={error} />
      {list?.length === 0 && <Empty title="No service keys yet." />}
      {list?.map((k) => (
        <div key={k.id} className={k.revoked_ms ? "co-line row wrap muted" : "co-line row wrap"}>
          <span className="fill stack gap2">
            <span className="break">{k.name}</span>
            <span className="muted">{k.scopes.join(", ")} · {k.revoked_ms ? `revoked ${when(k.revoked_ms)}` : `last used ${when(k.last_used_ms) || "never"}`}</span>
          </span>
          {k.revoked_ms ? <span className="chip">revoked</span> : <Button variant="danger" size="sm" onClick={() => setRevoking(k)} aria-label={`Revoke ${k.name}`}>Revoke</Button>}
        </div>
      ))}
      {revoking && (
        <Confirm title={`revoke ${revoking.name}`} yes={`Revoke ${revoking.name}`} onClose={() => setRevoking(null)}
          onYes={async () => { await co("POST", `/service-keys/${revoking.id}/revoke`); await done(); toast(`Key ${revoking.name} revoked.`); }}>
          <p>Tools using <span className="vio">{revoking.name}</span> lose access at once. A revoked key cannot be turned on again; create a new one instead.</p>
        </Confirm>
      )}
    </>
  );
}

/// Name and scopes; the new key is shown once, in the same popup.
function KeyForm({ close, done }: { close: () => void; done: () => unknown }) {
  const [name, setName] = useState("");
  const [scopes, setScopes] = useState<string[]>(["tasks:read"]);
  const [token, setToken] = useState<string | null>(null);
  const act = useAction();
  const toast = useToast();
  if (token) {
    return (
      <Modal title={`key ${name} created`} onClose={close} narrow>
        <div className="stack">
          <p>Copy the key now. It is shown only once; after this popup closes nobody can see it again.</p>
          <pre className="code" role="status">{token}</pre>
          <div className="row wrap">
            <Button variant="primary" autoFocus onClick={() => navigator.clipboard?.writeText(token).then(() => toast("Key copied."), () => toast("Copying failed: select the key by hand."))}>Copy</Button>
            <Button onClick={close}>Done</Button>
          </div>
        </div>
      </Modal>
    );
  }
  return (
    <Modal title="new service key" onClose={close} narrow>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(async () => setToken((await co("POST", "/service-keys", { name: name.trim(), scopes })).token), done);
      }}>
        <Field label="Name" hint="Say which tool uses it.">
          <input value={name} onChange={(e) => setName(e.target.value)} placeholder="e.g. deck-sync" required autoComplete="off" spellCheck={false} autoFocus />
        </Field>
        <div className="stack gap2" role="group" aria-labelledby="co-scopes">
          <span id="co-scopes" className="muted">Scopes</span>
          {SCOPES.map(([s, what]) => (
            <label key={s} className="inline">
              <input type="checkbox" checked={scopes.includes(s)} onChange={(e) => setScopes(e.target.checked ? [...scopes, s] : scopes.filter((x) => x !== s))} />
              <span>{s} <span className="muted">{what}</span></span>
            </label>
          ))}
        </div>
        <ErrorLine error={act.error ?? (scopes.length ? null : "Pick at least one scope.")} />
        <FormActions busy={act.busy || scopes.length === 0} save="Create key" close={close} />
      </form>
    </Modal>
  );
}
