import { useState } from "react";
import { co, type Template } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { usePoll } from "../../poll";
import { href } from "../../router";
import { Button, Empty, ErrorLine, Field, Modal, useAction, useToast, when } from "../common";
import { FormActions, NotAllowed, SectionPane } from "./parts";

interface Source { id: string; name: string; url: string; commit: string; updated_ms: number }

/// Template sources pinned to commits (spec §11): moving to a new commit shows the diff first.
export function Templates({ slug, done }: { slug: string; done: () => unknown }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(
    async () => {
      const [sources, templates] = await Promise.all([call("GET", "/templates/sources") as Promise<Source[]>, call("GET", "/templates") as Promise<Template[]>]);
      return { sources, templates };
    },
    0,
    [slug],
  );
  const [adding, setAdding] = useState(false);
  const [update, setUpdate] = useState<Source | null>(null);
  const act = useAction();
  const refresh = async () => { await reload(); await done(); };
  useHotkeys(error === "not allowed" ? [] : [{ key: "n", text: "add source", status: true, run: () => setAdding(true) }]);
  if (error === "not allowed") return <SectionPane slug={slug} title="agent templates"><NotAllowed what="Agent templates" /></SectionPane>;
  return (
    <SectionPane slug={slug} title="agent templates" className="flush">
      <div className="tools">
        <Button variant="primary" onClick={() => setAdding(true)}>[n] Add source</Button>
        <span className="muted fill">Git repositories with AGENT.md templates, pinned to a commit.</span>
      </div>
      <ErrorLine error={error ?? act.error} />
      {data && data.sources.length === 0 && <Empty title="No template sources yet." hint="Press n to add one." />}
      {data?.sources.map((s) => {
        const list = data.templates.filter((t) => t.source_id === s.id);
        return (
          <div key={s.id} className="co-line stack gap2">
            <div className="row wrap">
              <span className="vio">{s.name}</span>
              <span className="muted fill break">{s.url} @ <code>{s.commit.slice(0, 7)}</code> · pinned {when(s.updated_ms)}</span>
              <Button size="sm" onClick={() => setUpdate(s)}>Update…</Button>
            </div>
            {list.length === 0 && <p className="muted">No templates at this commit.</p>}
            {list.map((t) => (
              <div key={t.path} className="row wrap co-sub-line">
                <span className="fill">
                  {t.name ?? t.path} <span className="muted">{t.path}</span>
                  {t.description && <span className="prose co-small dim co-block">{t.description}</span>}
                </span>
                <label className="inline">
                  <input type="checkbox" checked={t.personal} disabled={act.busy} aria-label={`People may use ${t.name ?? t.path} for personal agents`}
                    onChange={(e) => act.run(() => call("PUT", `/templates/sources/${s.id}/personal`, { path: t.path, personal: e.target.checked }), refresh)} /> personal
                </label>
                <a className="btn sm" href={href({ view: "agents", slug })}>Create agent →</a>
              </div>
            ))}
          </div>
        );
      })}
      {adding && <AddSource slug={slug} close={() => setAdding(false)} done={refresh} />}
      {update && <UpdateSource slug={slug} source={update} close={() => setUpdate(null)} done={refresh} />}
    </SectionPane>
  );
}

function AddSource({ slug, close, done }: { slug: string; close: () => void; done: () => unknown }) {
  const [form, setForm] = useState({ name: "", url: "", commit: "" });
  const act = useAction();
  return (
    <Modal title="add a template source" onClose={close}>
      <form className="grid2" onSubmit={(e) => { e.preventDefault(); act.run(() => co(slug)("POST", "/templates/sources", form), async () => { await done(); close(); }); }}>
        <Field label="Name"><input value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} placeholder="e.g. acme/agents" required autoComplete="off" autoFocus /></Field>
        <Field label="Git URL"><input value={form.url} onChange={(e) => setForm({ ...form, url: e.target.value })} placeholder="https://…" required autoComplete="off" /></Field>
        <div className="full">
          <Field label="Commit" hint="the full 40-character hash; templates change only when you pin a new commit">
            <input value={form.commit} onChange={(e) => setForm({ ...form, commit: e.target.value.trim() })} pattern="[0-9a-f]{40}" required autoComplete="off" spellCheck={false} />
          </Field>
        </div>
        <div className="full"><ErrorLine error={act.error} /></div>
        <FormActions busy={act.busy} save="Add" close={close} />
      </form>
    </Modal>
  );
}

/// New commit → Show diff → Pin: nothing changes before the diff was seen.
function UpdateSource({ slug, source, close, done }: { slug: string; source: Source; close: () => void; done: () => unknown }) {
  const [commit, setCommit] = useState("");
  const [diff, setDiff] = useState<{ commit: string; text: string } | null>(null);
  const act = useAction();
  const toast = useToast();
  const call = co(slug);
  const shown = diff?.commit === commit ? diff : null;
  return (
    <Modal title={`update ${source.name}`} onClose={close}>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(async () => {
          const r = await call("POST", `/templates/sources/${source.id}/preview`, { commit });
          setDiff({ commit, text: r.diff || "(no template changes)" });
        });
      }}>
        <p className="muted">Pinned now: <code>{source.commit}</code></p>
        <Field label="New commit"><input value={commit} onChange={(e) => setCommit(e.target.value.trim())} placeholder="40-character commit hash" required autoComplete="off" spellCheck={false} autoFocus /></Field>
        <ErrorLine error={act.error} />
        <div className="row wrap">
          <Button type="submit" variant={shown ? "secondary" : "primary"} disabled={act.busy || !commit}>Show diff</Button>
          {shown && (
            <Button variant="primary" disabled={act.busy}
              onClick={() => act.run(() => call("PUT", `/templates/sources/${source.id}`, { commit }), async () => { await done(); toast(`${source.name} pinned to ${commit.slice(0, 7)}.`); close(); })}>
              Pin {commit.slice(0, 7)}
            </Button>
          )}
          <Button onClick={close}>Cancel</Button>
        </div>
        {shown && <pre className="code co-diff">{shown.text}</pre>}
      </form>
    </Modal>
  );
}
