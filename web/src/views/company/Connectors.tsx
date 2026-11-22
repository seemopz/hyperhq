import { useState } from "react";
import { co, type Project } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { usePoll } from "../../poll";
import { href } from "../../router";
import { Button, Empty, ErrorLine, Field, Modal, Pane, useAction, useShell, useToast } from "../common";
import { connectorSecrets, PRESETS, settle, type Connector, type Preset, type Secret } from "./model";
import { FormActions, useCursor } from "./parts";

export const CONNECTOR_TEMPLATE = `{
  "name": "github",
  "kind": "stdio",
  "command": "/usr/local/bin/github-mcp-server",
  "args": ["stdio", "--toolsets=default,actions", "--exclude-tools=delete_repository"],
  "env": { "GITHUB_PERSONAL_ACCESS_TOKEN": "secret:github:token" }
}`;

/// The command or URL a connector starts.
export const connectorTarget = (k: Connector) => k.url ?? [k.command, ...(k.args ?? [])].filter(Boolean).join(" ");

/// MCP servers the company's agents may use (spec §9): a cursor (j/k), admins edit (e), remove (x, with undo) and add (n).
export function ConnectorsView() {
  const call = co;
  const admin = useShell().role === "admin";
  const toast = useToast();
  const { data, error, reload } = usePoll(
    async () => {
      const [connectors, projects, secrets] = await Promise.all([
        call("GET", "/connectors") as Promise<Connector[]>,
        (call("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
        settle(call("GET", "/secrets") as Promise<Secret[]>),
      ]);
      return { connectors, projects, secrets: secrets.ok };
    },
    0,
    [],
  );
  const list = data?.connectors ?? [];
  const cursor = useCursor(list.map((k) => k.name), "connector");
  // The connector being edited ("" = a new one); saving under another name in use would replace that one.
  const [editing, setEditing] = useState<Connector | "" | null>(null);
  const act = useAction();
  const cur = list.find((k) => k.name === cursor.cur);
  const has = (s: string) => data?.secrets?.some((x) => x.name === s) ?? true;
  const missing = list.filter((k) => connectorSecrets(k).some((s) => !has(s))).length;
  const remove = async (k: Connector) => {
    if (!(await act.run(() => call("DELETE", `/connectors/${encodeURIComponent(k.name)}`), reload))) return;
    toast(`Connector ${k.name} removed.`, () => act.run(() => call("PUT", `/connectors/${encodeURIComponent(k.name)}?create=true`, k), reload));
  };
  useHotkeys([
    { key: "j/k", text: "select", status: true, run: (key) => cursor.move(key === "j" ? 1 : -1) },
    ...(admin ? [
      { key: "e", text: "edit", status: true, run: () => (cur ? setEditing(cur) : toast("No connectors yet. Press n to add one.")) },
      { key: "x", text: "remove", status: true, run: () => (cur ? remove(cur) : toast("No connectors yet. Press n to add one.")) },
      { key: "n", text: "new connector", status: true, run: () => setEditing("") },
    ] : []),
  ]);
  return (
    <Pane name="list" h1 className="full flush co" title={<>connectors <span className="co-sub">· {list.length}{missing > 0 && <span className="warn"> · {missing} missing a secret</span>}</span></>}>
      <div className="tools">
        <span className="muted fill">Connectors give agents tools like GitHub or Nextcloud. Agents list the ones they use under <code>connectors:</code> in their AGENT.md; projects add theirs to every run.</span>
        {admin ? <Button variant="primary" onClick={() => setEditing("")} data-guide="new-connector">[n] New connector</Button> : <span className="muted">Only company admins change connectors.</span>}
        <span className="fhint">{admin ? "j/k select · e edit · x remove" : "j/k select"}</span>
      </div>
      <ErrorLine error={error ?? act.error} />
      {data && list.length === 0 && <Empty title="No connectors yet." hint={admin ? "Press n to add one." : undefined} />}
      {list.map((k) => {
        const used = data!.projects.filter((p) => p.connectors.includes(k.name)).map((p) => p.name);
        const need = connectorSecrets(k);
        const miss = need.filter((s) => !has(s));
        return (
          <div key={k.name} className="co-line co-row stack gap2 co-conn" {...cursor.row(k.name)}>
            <div className="row wrap">
              <span className="vio co-cname">{k.name}</span>
              <span className="muted fill break co-ccmd">{k.kind} {connectorTarget(k)}</span>
              {admin && (
                <span className="row co-acts">
                  <Button size="sm" onClick={() => setEditing(k)} aria-label={`Edit ${k.name}`}>Edit</Button>
                  <Button variant="danger" size="sm" disabled={act.busy} onClick={() => remove(k)} aria-label={`Remove ${k.name}`}>Remove</Button>
                </span>
              )}
            </div>
            <div className="row wrap muted co-meta">
              <span>{used.length ? `projects ${used.join(", ")}` : "no project adds it"}</span>
              {admin && (need.length === 0 ? <span>no secrets</span> : miss.length
                ? miss.map((s) => <a key={s} className="warn" href={href({ view: "admin", section: "secrets" })}>! secret {s} is not set</a>)
                : <span><span className="ok" aria-hidden="true">✓</span> secret{need.length > 1 ? "s" : ""} {need.join(", ")} set</span>)}
            </div>
          </div>
        );
      })}
      {data && list.length > 0 && <p className="hint co-line">Which agents use a connector is not available yet: their AGENT.md lists are not in the API.</p>}
      {editing === "" && <NewConnector close={() => setEditing(null)} done={reload} />}
      {editing && <ConnectorForm from={editing} close={() => setEditing(null)} done={reload} />}
    </Pane>
  );
}

/// Pick a kind (GitHub, Nextcloud, any URL, a program), fill in a few fields, tokens included; JSON for everything else.
function NewConnector({ close, done }: { close: () => void; done: () => unknown }) {
  const [preset, setPreset] = useState<Preset | "json">(PRESETS[0]);
  if (preset === "json") return <ConnectorForm from={null} close={close} done={done} back={() => setPreset(PRESETS[0])} />;
  return (
    <Modal title="new connector" onClose={close}>
      <div className="stack">
        <div className="stack gap2" role="radiogroup" aria-label="Kind of connector">
          {PRESETS.map((p) => (
            <label key={p.id} className="inline">
              <input type="radio" name="co-preset" checked={p === preset} onChange={() => setPreset(p)} />
              <span>{p.label} <span className="muted">{p.hint}</span></span>
            </label>
          ))}
          <label className="inline">
            <input type="radio" name="co-preset" checked={false} onChange={() => setPreset("json")} />
            <span>JSON <span className="muted">Write the connector by hand, for experts.</span></span>
          </label>
        </div>
        <PresetForm key={preset.id} preset={preset} close={close} done={done} />
      </div>
    </Modal>
  );
}

/// The preset's fields; saving creates the connector, then stores its secrets.
function PresetForm({ preset, close, done }: { preset: Preset; close: () => void; done: () => unknown }) {
  const [name, setName] = useState(preset.name);
  const [v, setV] = useState<Record<string, string>>(() => Object.fromEntries(preset.fields.map((f) => [f.key, f.value ?? ""])));
  const act = useAction();
  const toast = useToast();
  const save = () =>
    act.run(async () => {
      const { connector, secrets } = preset.build(name.trim(), v);
      // The connector first: a name in use is refused before any secret is written.
      await co("PUT", `/connectors/${encodeURIComponent(connector.name)}?create=true`, connector);
      for (const [k, value] of Object.entries(secrets)) await co("PUT", `/secrets/${encodeURIComponent(k)}`, { value });
    }, async () => { await done(); toast(`Connector ${name.trim()} added.`); close(); });
  return (
    <form className="stack" onSubmit={(e) => { e.preventDefault(); save(); }}>
      <Field label="Name" hint="Agents list it by this name under connectors: in their AGENT.md. a–z, 0–9 and -.">
        <input value={name} onChange={(e) => setName(e.target.value)} required pattern="[a-z0-9\-]{1,40}" autoComplete="off" spellCheck={false} autoFocus={!preset.name} />
      </Field>
      {preset.fields.map((f, i) => (
        <Field key={f.key} label={f.optional ? <>{f.label} <span className="muted">optional</span></> : f.label}
          hint={f.secret ? <>{f.hint ? `${f.hint} ` : ""}Stored encrypted as a secret; never shown again.</> : f.hint}>
          <input type={f.secret ? "password" : "text"} value={v[f.key]} onChange={(e) => setV({ ...v, [f.key]: e.target.value })} placeholder={f.placeholder}
            required={!f.optional} autoComplete={f.secret ? "new-password" : "off"} spellCheck={false} autoFocus={!!preset.name && i === 0} />
        </Field>
      ))}
      <ErrorLine error={act.error} />
      <FormActions busy={act.busy} save="Add connector" close={close} />
    </form>
  );
}

/// The connector as JSON; a new name must be free (the server refuses to replace a connector the page did not open).
function ConnectorForm({ from, close, done, back }: { from: Connector | null; close: () => void; done: () => unknown; back?: () => void }) {
  const [text, setText] = useState(() => (from ? JSON.stringify(from, null, 2) : CONNECTOR_TEMPLATE));
  const act = useAction();
  const save = () =>
    act.run(async () => {
      let k: Connector;
      try {
        k = JSON.parse(text);
      } catch (e) {
        throw new Error(`Not valid JSON: ${e instanceof Error ? e.message : e}`);
      }
      await co("PUT", `/connectors/${encodeURIComponent(String(k.name))}${k.name === from?.name ? "" : "?create=true"}`, k);
    }, async () => { await done(); close(); });
  return (
    <Modal title={from ? `edit ${from.name}` : "new connector"} onClose={close}>
      <form className="stack" onSubmit={(e) => { e.preventDefault(); save(); }}>
        <Field label="Connector (JSON)" hint={<>"kind" is stdio (with an absolute "command" and "args") or http (with "url"). Secrets as "secret:name". Other fields are refused.</>}>
          <textarea className="code" rows={10} value={text} onChange={(e) => setText(e.target.value)} spellCheck={false} autoFocus />
        </Field>
        <ErrorLine error={act.error} />
        <div className="row wrap">
          <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
          {back && <Button onClick={back}>Back to the form</Button>}
          <Button onClick={close}>Cancel</Button>
        </div>
      </form>
    </Modal>
  );
}
