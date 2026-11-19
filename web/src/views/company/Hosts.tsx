import { useState } from "react";
import { co } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { usePoll } from "../../poll";
import { Button, Empty, ErrorLine, Field, Modal, Pane, useAction, useShell, useToast, when } from "../common";
import type { Host } from "./model";
import { FormActions, useCursor } from "./parts";

/// The command "Add Mac" shows: run on the Mac from a HyperHQ checkout, with sudo.
export const setupCommand = (name: string, publicKey: string) => `sudo sh ops/mac-host-setup.sh --name ${name} --key '${publicKey}'`;

export type SetupLine = { name: string; target: string; port: number; host_keys: string[] };

/// The setup script's one JSON line, wherever it is in a paste (a prompt line before it, CRLF).
export function parseSetupLine(text: string): SetupLine | { error: string } {
  for (const line of text.split(/\r?\n/).map((l) => l.trim()).reverse()) {
    if (!line.startsWith("{")) continue;
    try {
      const v = JSON.parse(line);
      if (v?.hyperhq_host === 1 && typeof v.target === "string" && Array.isArray(v.host_keys)) {
        return { name: String(v.name ?? ""), target: v.target, port: Number(v.port ?? 22), host_keys: v.host_keys.map(String) };
      }
    } catch {
      // Not the line; keep looking.
    }
  }
  return { error: "Paste the last line the setup script printed (it starts with {\"hyperhq_host\":1)." };
}

const TONE: Record<Host["status"], [string, string]> = {
  ok: ["ok", "reachable"],
  down: ["warn", "unreachable"],
  unknown: ["muted", "not checked yet"],
  pending: ["muted", "waiting for setup"],
};

const put = (h: Partial<Host> & { name: string }, create = false) => {
  const { name, target, port, host_keys, labels, max_runs, paused } = h;
  return co("PUT", `/hosts/${encodeURIComponent(name)}${create ? "?create=true" : ""}`, { name, target, port, host_keys, labels, max_runs, paused });
};

/// Machines agents work on over SSH (remote hosts design 2026-11-19): health, pause, add a Mac.
export function HostsView() {
  const admin = useShell().role === "admin";
  const toast = useToast();
  const { data, error, reload } = usePoll(() => co("GET", "/hosts") as Promise<Host[]>, 10_000, []);
  const list = data ?? [];
  const cursor = useCursor(list.map((h) => h.name), "host");
  const cur = list.find((h) => h.name === cursor.cur);
  const [editing, setEditing] = useState<Host | null>(null);
  const [adding, setAdding] = useState<Host | "new" | null>(null);
  const act = useAction();
  const remove = (h: Host) => act.run(() => co("DELETE", `/hosts/${encodeURIComponent(h.name)}`), async () => { await reload(); toast(`Host ${h.name} removed; its key is deleted.`); });
  const pause = (h: Host) => act.run(() => put({ ...h, paused: !h.paused }), reload);
  useHotkeys([
    { key: "j/k", text: "select", status: true, run: (key) => cursor.move(key === "j" ? 1 : -1) },
    ...(admin ? [
      { key: "e", text: "edit", status: true, run: () => (cur ? setEditing(cur) : toast("No hosts yet. Press n to add a Mac.")) },
      { key: "p", text: "pause", status: true, run: () => (cur ? pause(cur) : toast("No hosts yet. Press n to add a Mac.")) },
      { key: "n", text: "add a Mac", status: true, run: () => setAdding("new") },
    ] : []),
  ]);
  return (
    <Pane name="list" h1 className="full flush co" title={<>remote hosts <span className="co-sub">· {list.length}</span></>}>
      <div className="tools">
        <span className="muted fill">Agents with <code>hosts: [label]</code> in their AGENT.md work on these machines over SSH. They start only while a host with the label is reachable, not paused and has room.</span>
        {admin ? <Button variant="primary" onClick={() => setAdding("new")}>[n] Add Mac</Button> : <span className="muted">Only company admins change hosts.</span>}
        <span className="fhint">{admin ? "j/k select · e edit · p pause" : "j/k select"}</span>
      </div>
      <ErrorLine error={error ?? act.error} />
      {data && list.length === 0 && <Empty title="No remote hosts yet." hint={admin ? "Press n to add a Mac." : undefined} />}
      {list.map((h) => {
        const [tone, label] = TONE[h.status];
        return (
          <div key={h.name} className="co-line co-row stack gap2" {...cursor.row(h.name)}>
            <div className="row wrap">
              <span className={tone} aria-hidden="true">●</span>
              <span className="vio">{h.name}</span>
              <span className="muted fill break">{[h.name, ...h.labels].join(", ")}{h.target ? ` · ${h.target}` : ""}</span>
              {admin && (
                <span className="row co-acts">
                  <Button size="sm" disabled={act.busy} onClick={() => pause(h)} aria-label={`${h.paused ? "Resume" : "Pause"} ${h.name}`}>{h.paused ? "Resume" : "Pause"}</Button>
                  <Button size="sm" onClick={() => (h.status === "pending" ? setAdding(h) : setEditing(h))} aria-label={`Edit ${h.name}`}>{h.status === "pending" ? "Finish setup" : "Edit"}</Button>
                  <Button variant="danger" size="sm" disabled={act.busy} onClick={() => remove(h)} aria-label={`Remove ${h.name}`}>Remove</Button>
                </span>
              )}
            </div>
            <div className="row wrap muted">
              <span className={tone}>{h.paused ? "paused" : label}</span>
              <span>{h.in_use}/{h.max_runs} runs</span>
              {h.last_ok_ms !== null && <span>last reachable {when(h.last_ok_ms)}</span>}
              {h.status === "down" && h.error && <span className="warn break">{h.error}</span>}
            </div>
          </div>
        );
      })}
      {adding && <AddMac from={adding === "new" ? null : adding} close={() => setAdding(null)} done={reload} />}
      {editing && <HostForm from={editing} close={() => setEditing(null)} done={reload} />}
    </Pane>
  );
}

/// Name and labels → a key pair made on the server → the command for the Mac → paste its line back.
function AddMac({ from, close, done }: { from: Host | null; close: () => void; done: () => unknown }) {
  const [name, setName] = useState(from?.name ?? "mac");
  const [labels, setLabels] = useState(from ? from.labels.join(", ") : "xcode");
  const [publicKey, setPublicKey] = useState(from?.public_key ?? "");
  const [paste, setPaste] = useState("");
  const act = useAction();
  const toast = useToast();
  const list = labels.split(",").map((l) => l.trim()).filter(Boolean);
  const makeKey = () =>
    act.run(async () => {
      // A new Mac never takes over a host of the same name; "Finish setup" re-keys its own.
      const r = (await co("POST", `/hosts/${encodeURIComponent(name.trim())}/key${from ? "" : "?create=true"}`, { labels: list })) as { public_key: string };
      setPublicKey(r.public_key);
    }, done);
  const finish = () =>
    act.run(async () => {
      const line = parseSetupLine(paste);
      if ("error" in line) throw new Error(line.error);
      if (line.name && line.name !== name.trim()) throw new Error(`The script was run for ${line.name}, not ${name.trim()}.`);
      await put({ name: name.trim(), target: line.target, port: line.port, host_keys: line.host_keys, labels: list, max_runs: from?.max_runs ?? 1, paused: from?.paused ?? false });
    }, async () => { await done(); toast(`Host ${name.trim()} added; HyperHQ checks it now.`); close(); });
  const command = publicKey ? setupCommand(name.trim(), publicKey) : "";
  return (
    <Modal title={from ? `finish setup of ${from.name}` : "add a Mac"} onClose={close}>
      {!publicKey ? (
        <form className="stack" onSubmit={(e) => { e.preventDefault(); makeKey(); }}>
          <Field label="Name" hint="a–z, 0–9 and -. Agents can use it as a label too.">
            <input value={name} onChange={(e) => setName(e.target.value)} required pattern="[a-z0-9\-]{1,32}" autoComplete="off" spellCheck={false} autoFocus />
          </Field>
          <Field label="Labels" hint={<>Comma-separated. Agents ask for one with <code>hosts: [xcode]</code>.</>}>
            <input value={labels} onChange={(e) => setLabels(e.target.value)} autoComplete="off" spellCheck={false} />
          </Field>
          <ErrorLine error={act.error} />
          <FormActions busy={act.busy} save="Make key" close={close} />
        </form>
      ) : (
        <form className="stack" onSubmit={(e) => { e.preventDefault(); finish(); }}>
          <Field label="1. On the Mac, in a HyperHQ checkout" hint="It creates the user hyperhq-agent, turns on Remote Login and prepares Xcode. The private key stays on the server.">
            <textarea className="code" rows={3} readOnly value={command} onFocus={(e) => e.currentTarget.select()} />
          </Field>
          <div>
            <Button onClick={() => navigator.clipboard?.writeText(command).then(() => toast("Command copied."), () => toast("Copying failed: select the command by hand."))}>Copy command</Button>
          </div>
          <Field label="2. Paste what the script printed">
            <textarea className="code" rows={4} value={paste} onChange={(e) => setPaste(e.target.value)} spellCheck={false} autoFocus />
          </Field>
          <ErrorLine error={act.error} />
          <FormActions busy={act.busy} save="Add host" close={close} />
        </form>
      )}
    </Modal>
  );
}

/// Address, host keys, labels and room of a set-up host.
function HostForm({ from, close, done }: { from: Host; close: () => void; done: () => unknown }) {
  const [v, setV] = useState({
    target: from.target ?? "",
    port: String(from.port ?? 22),
    host_keys: (from.host_keys ?? []).join("\n"),
    labels: from.labels.join(", "),
    max_runs: String(from.max_runs),
  });
  const act = useAction();
  const save = () =>
    act.run(() => put({
      name: from.name,
      target: v.target.trim(),
      port: Number(v.port),
      host_keys: v.host_keys.split("\n").map((l) => l.trim()).filter(Boolean),
      labels: v.labels.split(",").map((l) => l.trim()).filter(Boolean),
      max_runs: Number(v.max_runs),
      paused: from.paused,
    }), async () => { await done(); close(); });
  const set = (k: keyof typeof v) => (e: { target: { value: string } }) => setV({ ...v, [k]: e.target.value });
  return (
    <Modal title={`edit ${from.name}`} onClose={close}>
      <form className="stack" onSubmit={(e) => { e.preventDefault(); save(); }}>
        <Field label="Address" hint="user@host, e.g. hyperhq-agent@mac.tailnet.ts.net">
          <input value={v.target} onChange={set("target")} required autoComplete="off" spellCheck={false} autoFocus />
        </Field>
        <Field label="Port">
          <input type="number" min={1} max={65535} value={v.port} onChange={set("port")} required />
        </Field>
        <Field label="Host keys" hint="One per line, as ssh-keyscan prints them. Connections to any other key are refused.">
          <textarea className="code" rows={3} value={v.host_keys} onChange={set("host_keys")} spellCheck={false} />
        </Field>
        <Field label="Labels" hint="Comma-separated.">
          <input value={v.labels} onChange={set("labels")} autoComplete="off" spellCheck={false} />
        </Field>
        <Field label="Runs at once" hint="Agents that may work on it at the same time.">
          <input type="number" min={1} max={20} value={v.max_runs} onChange={set("max_runs")} required />
        </Field>
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save="Save" close={close} />
      </form>
    </Modal>
  );
}
