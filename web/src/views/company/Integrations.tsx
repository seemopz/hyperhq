import { useState } from "react";
import { co, type Project } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { usePoll } from "../../poll";
import { href } from "../../router";
import { Button, Empty, ErrorLine, Field, Modal, useAction, useToast } from "../common";
import { settle, type Gate, type Secret } from "./model";
import { FormActions, NotAllowed, SectionPane } from "./parts";

/// "✓ token from secret x" or a link to the secrets page when it is not set; nothing while the secrets are unknown.
function SecretState({ slug, name, secrets, what }: { slug: string; name: string; secrets: Secret[] | null; what: string }) {
  if (!secrets) return <span className="muted">{what} from secret {name}</span>;
  return secrets.some((s) => s.name === name)
    ? <span className="muted"><span className="ok" aria-hidden="true">✓</span> {what} from secret {name}</span>
    : <a className="warn" href={href({ view: "secrets", slug })}>! secret {name} is not set</a>;
}

/// External approval gates (spec §7; docs/approval-gate-interface.md). Removing offers undo.
export function Gates({ slug }: { slug: string }) {
  const call = co(slug);
  const toast = useToast();
  const { data, error, reload } = usePoll(
    async () => {
      const [gates, secrets] = await Promise.all([call("GET", "/gates") as Promise<Gate[]>, settle(call("GET", "/secrets") as Promise<Secret[]>)]);
      return { gates, secrets: secrets.ok };
    },
    0,
    [slug],
  );
  const [adding, setAdding] = useState(false);
  const act = useAction();
  useHotkeys(error === "not allowed" ? [] : [{ key: "n", text: "new gate", status: true, run: () => setAdding(true) }]);
  if (error === "not allowed") return <SectionPane slug={slug} title="approval gates"><NotAllowed what="Approval gates" /></SectionPane>;
  const remove = async (g: Gate) => {
    if (!(await act.run(() => call("DELETE", `/gates/${encodeURIComponent(g.name)}`), reload))) return;
    toast(`Gate ${g.name} removed.`, () => act.run(() => call("PUT", `/gates/${encodeURIComponent(g.name)}`, g), reload));
  };
  return (
    <SectionPane slug={slug} title={`approval gates ${data?.gates.length ?? ""}`} className="flush">
      <div className="tools">
        <Button variant="primary" onClick={() => setAdding(true)}>[n] New gate</Button>
        <span className="muted fill">Before steps like a deploy, an agent asks a gate. HyperHQ calls the gate's URL with its token; the gate approves, denies or asks its own approvers, and the inbox shows the answer.</span>
      </div>
      <ErrorLine error={error ?? act.error} />
      {data && data.gates.length === 0 && <Empty title="No gates yet." hint="Agents then go ahead without asking." />}
      {data?.gates.map((g) => (
        <div key={g.name} className="co-line row wrap">
          <span className="fill stack gap2">
            <span><span className="vio">{g.name}</span> <span className="muted break">{g.url}</span></span>
            <SecretState slug={slug} name={g.token_secret} secrets={data.secrets} what="token" />
          </span>
          <Button variant="danger" size="sm" disabled={act.busy} onClick={() => remove(g)} aria-label={`Remove gate ${g.name}`}>Remove</Button>
        </div>
      ))}
      {adding && <NewGate slug={slug} secrets={data?.secrets ?? []} close={() => setAdding(false)} done={reload} />}
    </SectionPane>
  );
}

function NewGate({ slug, secrets, close, done }: { slug: string; secrets: Secret[]; close: () => void; done: () => unknown }) {
  const [form, setForm] = useState({ name: "", url: "", token_secret: "" });
  const act = useAction();
  return (
    <Modal title="new gate" onClose={close}>
      <form className="grid2" onSubmit={(e) => { e.preventDefault(); act.run(() => co(slug)("PUT", `/gates/${encodeURIComponent(form.name)}`, form), async () => { await done(); close(); }); }}>
        <Field label="Name" hint="Agents ask for it by this name.">
          <input value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value.trim() })} placeholder="e.g. deploy" required autoComplete="off" autoFocus />
        </Field>
        <Field label="URL"><input type="url" value={form.url} onChange={(e) => setForm({ ...form, url: e.target.value })} placeholder="https://" required autoComplete="off" /></Field>
        <div className="full">
          <Field label="Token secret" hint="The name of a secret (Secrets page); its value is sent as the token.">
            <input list="co-gate-secrets" value={form.token_secret} onChange={(e) => setForm({ ...form, token_secret: e.target.value.trim() })} placeholder="e.g. gate:deploy" required autoComplete="off" />
          </Field>
          <datalist id="co-gate-secrets">{secrets.map((s) => <option key={s.name} value={s.name} />)}</datalist>
        </div>
        <div className="full"><ErrorLine error={act.error} /></div>
        <FormActions busy={act.busy} save="Add gate" close={close} />
      </form>
    </Modal>
  );
}

interface Mirror {
  config: { url: string; user: string } | null;
  boards: { project_id: string; board_id: number; stacks: Record<string, number> }[];
  folders: { project_id: string | null; path: string }[];
  password_secret: string;
}

const STACKS = ["open", "in_progress", "done"];

/// Deck boards and folders mirrored to projects (spec §4). HyperHQ wins conflicts; Deck's version goes to the thread.
export function DeckMirror({ slug, projects }: { slug: string; projects: Project[] }) {
  const call = co(slug);
  const toast = useToast();
  const { data, error, reload } = usePoll(
    async () => {
      const [mirror, secrets] = await Promise.all([call("GET", "/nextcloud") as Promise<Mirror>, settle(call("GET", "/secrets") as Promise<Secret[]>)]);
      return { mirror, secrets: secrets.ok };
    },
    0,
    [slug],
  );
  const [link, setLink] = useState<"board" | "folder" | null>(null);
  const [cfg, setCfg] = useState<{ url: string; user: string } | null>(null);
  const [result, setResult] = useState<string | null>(null);
  const act = useAction();
  if (error === "not allowed") return <SectionPane slug={slug} title="nextcloud deck mirror"><NotAllowed what="the Deck mirror" /></SectionPane>;
  if (!data) return <SectionPane slug={slug} title="nextcloud deck mirror"><ErrorLine error={error} /></SectionPane>;
  const m = data.mirror;
  const current = cfg ?? m.config ?? { url: "", user: "" };
  const name = (id: string | null) => (id ? projects.find((p) => p.id === id)?.name ?? id : "the company");
  const unlink = async (text: string, del: () => Promise<unknown>, undo: () => Promise<unknown>) => {
    if (await act.run(del, reload)) toast(text, () => act.run(undo, reload));
  };
  return (
    <SectionPane slug={slug} title="nextcloud deck mirror" className="flush">
      <div className="co-line stack gap2">
        {m.config
          ? <p><span className="ok" aria-hidden="true">✓</span> Configured · <span className="vio">{m.config.url.replace(/^https?:\/\//, "")}</span> as {m.config.user}</p>
          : <p className="muted">Not connected yet: enter the Nextcloud URL and user under Connection settings.</p>}
        <p><SecretState slug={slug} name={m.password_secret} secrets={data.secrets} what="app password" /></p>
        <p className="hint">Last sync and its errors are not available yet; Sync now reports its own result.</p>
        <ErrorLine error={act.error} />
        {m.config && (
          <div className="row wrap">
            <Button variant="primary" disabled={act.busy} onClick={() => act.run(async () => setResult(`${(await call("POST", "/nextcloud/sync")).changed} changes`))}>Sync now</Button>
            {result && <span className="muted" role="status">{result}</span>}
          </div>
        )}
      </div>
      {m.config && (
        <div className="tools">
          <Button onClick={() => setLink("board")}>+ Link board</Button>
          <Button onClick={() => setLink("folder")}>+ Link folder</Button>
        </div>
      )}
      {m.boards.map((b) => (
        <div key={`board:${b.project_id}`} className="co-line row wrap">
          <span className="fill stack gap2">
            <span>tasks of <span className="vio">{name(b.project_id)}</span> ↔ Deck board {b.board_id}</span>
            <span className="muted">{Object.entries(b.stacks).sort(([a], [z]) => STACKS.indexOf(a) - STACKS.indexOf(z)).map(([k, v]) => `${k.replace(/_/g, " ")} → stack ${v}`).join(" · ")}</span>
          </span>
          <Button variant="danger" size="sm" disabled={act.busy} onClick={() => unlink(`${name(b.project_id)} unlinked from board ${b.board_id}.`,
            () => call("DELETE", `/projects/${b.project_id}/deck`),
            () => call("PUT", `/projects/${b.project_id}/deck`, { board_id: b.board_id, stacks: b.stacks }))}>Unlink</Button>
        </div>
      ))}
      {m.folders.map((f) => (
        <div key={`folder:${f.project_id ?? ""}`} className="co-line row wrap">
          <span className="fill">documents of <span className="vio">{name(f.project_id)}</span> ↔ folder {f.path}</span>
          <Button variant="danger" size="sm" disabled={act.busy} onClick={() => unlink(`${name(f.project_id)} unlinked from ${f.path}.`,
            () => call("PUT", "/nextcloud/folders", { project_id: f.project_id, path: null }),
            () => call("PUT", "/nextcloud/folders", { project_id: f.project_id, path: f.path }))}>Unlink</Button>
        </div>
      ))}
      <details className="more co-line" open={!m.config}>
        <summary>Connection settings</summary>
        <form className="grid2" onSubmit={(e) => { e.preventDefault(); act.run(() => call("PUT", "/nextcloud", current), async () => { await reload(); setCfg(null); toast("Connection saved."); }); }}>
          <Field label="URL"><input type="url" value={current.url} onChange={(e) => setCfg({ ...current, url: e.target.value })} placeholder="https://cloud.example.org" required /></Field>
          <Field label="User"><input value={current.user} onChange={(e) => setCfg({ ...current, user: e.target.value })} required autoComplete="off" /></Field>
          <p className="muted full">The app password goes in the secret {m.password_secret}.</p>
          <div className="full"><Button variant="primary" type="submit" disabled={act.busy}>Save</Button></div>
        </form>
      </details>
      {link === "board" && <LinkBoard slug={slug} projects={projects} close={() => setLink(null)} done={reload} />}
      {link === "folder" && <LinkFolder slug={slug} projects={projects} close={() => setLink(null)} done={reload} />}
    </SectionPane>
  );
}

function LinkBoard({ slug, projects, close, done }: { slug: string; projects: Project[]; close: () => void; done: () => unknown }) {
  const [f, setF] = useState<Record<string, string>>({ project: "", board_id: "", open: "1", in_progress: "2", done: "3" });
  const act = useAction();
  const save = () => act.run(
    () => co(slug)("PUT", `/projects/${f.project}/deck`, { board_id: Number(f.board_id), stacks: Object.fromEntries(STACKS.map((k) => [k, Number(f[k])])) }),
    async () => { await done(); close(); },
  );
  return (
    <Modal title="link a board" onClose={close}>
      <form className="grid2" onSubmit={(e) => { e.preventDefault(); save(); }}>
        <Field label="Project">
          <select value={f.project} onChange={(e) => setF({ ...f, project: e.target.value })} required autoFocus>
            <option value="">pick a project…</option>
            {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        </Field>
        <Field label="Deck board id" hint="The number in the board's Deck URL.">
          <input inputMode="numeric" pattern="[0-9]+" value={f.board_id} onChange={(e) => setF({ ...f, board_id: e.target.value })} placeholder="e.g. 12" required autoComplete="off" />
        </Field>
        <div className="full stack gap2" role="group" aria-labelledby="co-stacks">
          <span id="co-stacks" className="muted">Stack id for each task status</span>
          <div className="grid3">
            {STACKS.map((k) => (
              <Field key={k} label={k.replace(/_/g, " ")}>
                <input inputMode="numeric" pattern="[0-9]+" value={f[k]} onChange={(e) => setF({ ...f, [k]: e.target.value })} required autoComplete="off" />
              </Field>
            ))}
          </div>
        </div>
        <div className="full"><ErrorLine error={act.error} /></div>
        <FormActions busy={act.busy} save="Link board" close={close} />
      </form>
    </Modal>
  );
}

function LinkFolder({ slug, projects, close, done }: { slug: string; projects: Project[]; close: () => void; done: () => unknown }) {
  const [project, setProject] = useState("");
  const [path, setPath] = useState("");
  const act = useAction();
  return (
    <Modal title="link a folder" onClose={close}>
      <form className="grid2" onSubmit={(e) => { e.preventDefault(); act.run(() => co(slug)("PUT", "/nextcloud/folders", { project_id: project || null, path }), async () => { await done(); close(); }); }}>
        <Field label="Documents of">
          <select value={project} onChange={(e) => setProject(e.target.value)} autoFocus>
            <option value="">the company</option>
            {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        </Field>
        <Field label="Nextcloud folder"><input value={path} onChange={(e) => setPath(e.target.value)} placeholder="e.g. HyperHQ/Docs" required autoComplete="off" /></Field>
        <div className="full"><ErrorLine error={act.error} /></div>
        <FormActions busy={act.busy} save="Link folder" close={close} />
      </form>
    </Modal>
  );
}
