import { useState } from "react";
import { co } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { usePoll } from "../../poll";
import { Button, Empty, ErrorLine, Field, Modal, Pane, useAction, useToast, when } from "../common";
import { missingSecrets, secretUsers, settle, type Connector, type Gate, type Key, type Secret } from "./model";
import { Confirm, FormActions, NotAllowed } from "./parts";

const SCOPES: [string, string][] = [
  ["tasks:read", "read tasks and comments"],
  ["tasks:write", "create and update tasks"],
  ["comments:write", "post comments"],
  ["agents:read", "read agents and their status"],
  ["runs:read", "read runs and their logs"],
];

/// Secrets for agents and service keys for other programs: values go in and never come out. Company admins.
export function SecretsView({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, reload } = usePoll(
    async () => {
      const [secrets, keys, connectors, gates] = await Promise.all([
        settle(call("GET", "/secrets") as Promise<Secret[]>),
        settle(call("GET", "/service-keys") as Promise<Key[]>),
        settle(call("GET", "/connectors") as Promise<Connector[]>),
        settle(call("GET", "/gates") as Promise<Gate[]>),
      ]);
      return { secrets, keys, connectors: connectors.ok ?? [], gates: gates.ok ?? [] };
    },
    0,
    [slug],
  );
  const [secretForm, setSecretForm] = useState<{ name: string; replace: boolean } | null>(null);
  const [keyForm, setKeyForm] = useState(false);
  const may = (s: { err: string | null } | undefined) => !!s && s.err !== "not allowed";
  useHotkeys([
    ...(may(data?.secrets) ? [{ key: "n", text: "new secret", status: true, run: () => setSecretForm({ name: "", replace: false }) }] : []),
    ...(may(data?.keys) ? [{ key: "K", text: "new service key", status: true, run: () => setKeyForm(true) }] : []),
  ]);
  if (!data) return null;
  return (
    <>
      <Pane name="secrets" h1 className="half co flush" title={<>secrets <span className="co-sub">· for agents</span></>}>
        {data.secrets.err === "not allowed" ? <div className="co-line"><NotAllowed what="Secrets" /></div> : (
          <Secrets slug={slug} list={data.secrets.ok} error={data.secrets.err} connectors={data.connectors} gates={data.gates}
            open={(name, replace) => setSecretForm({ name, replace })} done={reload} />
        )}
      </Pane>
      <Pane name="keys" className="half co flush" title="service keys">
        {data.keys.err === "not allowed" ? <div className="co-line"><NotAllowed what="Service keys" /></div> : (
          <Keys slug={slug} list={data.keys.ok} error={data.keys.err} open={() => setKeyForm(true)} done={reload} />
        )}
      </Pane>
      {secretForm && <SecretForm slug={slug} {...secretForm} users={secretUsers(secretForm.name, data.connectors, data.gates)} close={() => setSecretForm(null)} done={reload} />}
      {keyForm && <KeyForm slug={slug} close={() => setKeyForm(false)} done={reload} />}
    </>
  );
}

function Secrets(
  { slug, list, error, connectors, gates, open, done }:
  { slug: string; list: Secret[] | null; error: string | null; connectors: Connector[]; gates: Gate[]; open: (name: string, replace: boolean) => void; done: () => unknown },
) {
  const [deleting, setDeleting] = useState<Secret | null>(null);
  const toast = useToast();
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
      <p className="muted co-line">Values go in and never come out. CLAUDE_CODE_OAUTH_TOKEN goes to every run; other secrets only reach agents and connectors that list them. Which agents list a secret is not available yet.</p>
      <ErrorLine error={error} />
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
      {list?.map((s) => (
        <div key={s.name} className="co-line row wrap">
          <span className="fill stack gap2">
            <code className="vio break">{s.name}</code>
            <span className="muted">updated {when(s.updated_ms)} · {used(s.name)}</span>
          </span>
          <span className="row co-acts">
            <Button size="sm" onClick={() => open(s.name, true)} aria-label={`Replace ${s.name}`}>Replace</Button>
            <Button variant="danger" size="sm" onClick={() => setDeleting(s)} aria-label={`Delete ${s.name}`}>Delete</Button>
          </span>
        </div>
      ))}
      {deleting && (
        <Confirm title={`delete ${deleting.name}`} yes={`Delete ${deleting.name}`} onClose={() => setDeleting(null)}
          onYes={async () => { await co(slug)("DELETE", `/secrets/${encodeURIComponent(deleting.name)}`); await done(); toast(`Secret ${deleting.name} deleted.`); }}>
          <p><code className="vio">{deleting.name}</code> is {used(deleting.name)}. {deleting.name === "CLAUDE_CODE_OAUTH_TOKEN" ? "No run can start without it." : "They lose it with their next run."} The value cannot be brought back.</p>
        </Confirm>
      )}
    </>
  );
}

function SecretForm(
  { slug, name: initial, replace, users, close, done }:
  { slug: string; name: string; replace: boolean; users: string[]; close: () => void; done: () => unknown },
) {
  const [name, setName] = useState(initial);
  const [value, setValue] = useState("");
  const act = useAction();
  const toast = useToast();
  return (
    <Modal title={replace ? `replace ${initial}` : "new secret"} onClose={close} narrow>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(() => co(slug)("PUT", `/secrets/${encodeURIComponent(name.trim())}`, { value }), async () => { await done(); toast(`Secret ${name.trim()} ${replace ? "replaced" : "set"}.`); close(); });
      }}>
        {replace
          ? <p>Replace the value of <code className="vio">{initial}</code>. {users.length ? `Used by ${users.join(", ")}; they get` : "Agents get"} the new value with their next run.</p>
          : (
            <Field label="Name" hint="Agents and connectors refer to it as secret:name.">
              <input value={name} onChange={(e) => setName(e.target.value)} placeholder="e.g. github:token" required autoComplete="off" spellCheck={false} autoFocus={!initial} />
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

function Keys({ slug, list, error, open, done }: { slug: string; list: Key[] | null; error: string | null; open: () => void; done: () => unknown }) {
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
          onYes={async () => { await co(slug)("POST", `/service-keys/${revoking.id}/revoke`); await done(); toast(`Key ${revoking.name} revoked.`); }}>
          <p>Tools using <span className="vio">{revoking.name}</span> lose access at once. A revoked key cannot be turned on again; create a new one instead.</p>
        </Confirm>
      )}
    </>
  );
}

/// Name and scopes; the new key is shown once, in the same popup.
function KeyForm({ slug, close, done }: { slug: string; close: () => void; done: () => unknown }) {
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
        act.run(async () => setToken((await co(slug)("POST", "/service-keys", { name: name.trim(), scopes })).token), done);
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
