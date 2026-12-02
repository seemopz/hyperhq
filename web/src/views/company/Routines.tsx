import { useState } from "react";
import { co, type Project } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { usePoll } from "../../poll";
import { Button, Empty, ErrorLine, Field, Modal, Pane, useAction, useToast, when } from "../common";
import { activeProjects, cronText, type Routine } from "./model";
import { Confirm, FormActions, useCursor } from "./parts";

type Hook = { name: string; url: string; token: string; header: string };

/// A department's recurring work (spec §6.6): each firing creates a task; by cron, by hand or by webhook. `edit`: its lead and admins.
export function Routines({ projects, department, edit }: { projects: Project[]; department: string; edit: boolean }) {
  const call = co;
  const toast = useToast();
  const { data, error, reload } = usePoll(
    async () => {
      const [routines, agents] = await Promise.all([
        call("GET", "/routines") as Promise<Routine[]>,
        call("GET", "/agents") as Promise<{ id: string; name: string }[]>,
      ]);
      return { routines: routines.filter((r) => r.department_id === department), agents };
    },
    0,
    [department],
  );
  const routines = data?.routines ?? [];
  const cursor = useCursor(routines.map((r) => r.id), "routine");
  const [editing, setEditing] = useState<Routine | "new" | null>(null);
  const [deleting, setDeleting] = useState<Routine | null>(null);
  const [hook, setHook] = useState<Hook | null>(null);
  const act = useAction();
  const names = new Map(data?.agents.map((a) => [a.id, a.name]));
  const cur = routines.find((r) => r.id === cursor.cur);
  useHotkeys(!edit ? [] : [
    { key: "j/k", text: "select", status: true, run: (k) => cursor.move(k === "j" ? 1 : -1) },
    { key: "e", text: "edit", status: true, run: () => cur && setEditing(cur) },
    { key: "n", text: "new routine", status: true, run: () => setEditing("new") },
  ]);
  const webhook = (r: Routine, on: boolean) =>
    act.run(async () => {
      const v = (await call(on ? "POST" : "DELETE", `/routines/${r.id}/webhook`)) as { url_path: string; token: string; header: string } | null;
      setEditing(null);
      if (on && v) setHook({ name: r.name, url: location.origin + v.url_path, token: v.token, header: v.header });
      else toast(`Webhook of ${r.name} removed.`);
    }, reload);
  return (
    <Pane name="routines" title={`routines ${routines.length}`} className="full co flush">
      <div className="tools">
        {edit && <Button variant="primary" onClick={() => setEditing("new")}>[n] New routine</Button>}
        <span className="muted fill">Each firing creates a task in this department, for an agent if one is set.</span>
        {edit && <span className="fhint">j/k select · e edit</span>}
      </div>
      <ErrorLine error={error ?? act.error} />
      {data && routines.length === 0 && <Empty title="No routines yet." hint={edit ? "Press n to add one." : "The department's lead adds them."} />}
      {routines.map((r) => {
        const words = cronText(r.cron);
        return (
          <div key={r.id} className="co-line co-row row wrap co-top" {...cursor.row(r.id)}>
            <span className="fill stack gap2">
              <span>
                <span className={r.enabled ? "vio" : "muted"} aria-hidden="true">{r.enabled ? "●" : "○"}</span> {r.name}
                <span className="sr">, {r.enabled ? "enabled" : "disabled"}</span>
              </span>
              <span>{r.cron ? <>{words || r.cron} (server time) {words && <code className="muted">{r.cron}</code>}</> : <span className="muted">by hand or webhook only</span>}</span>
              <span className="muted">
                → {r.task_title}{r.assignee_agent_id ? ` @${names.get(r.assignee_agent_id) ?? "agent"}` : ""} · {r.overlap}
                {r.webhook ? " · webhook" : ""}{r.enabled && r.next_fire_ms ? ` · next ${when(r.next_fire_ms)}` : ""}
              </span>
              {r.last_fired_ms ? <span className="muted">last fired {when(r.last_fired_ms)}</span> : null}
            </span>
            {edit && <span className="row wrap co-acts">
              <label className="inline">
                <input type="checkbox" checked={r.enabled} disabled={act.busy}
                  onChange={(e) => act.run(() => call("PATCH", `/routines/${r.id}`, { enabled: e.target.checked }), reload)} /> Enabled
              </label>
              <Button size="sm" disabled={act.busy} onClick={() => act.run(() => call("POST", `/routines/${r.id}/fire`), async () => { await reload(); toast(`${r.name} fired: a task was created.`); })}>Run now</Button>
              <Button size="sm" onClick={() => setEditing(r)} aria-label={`Edit ${r.name}`}>Edit</Button>
            </span>}
          </div>
        );
      })}
      {editing && (
        <RoutineForm routine={editing === "new" ? undefined : editing} agents={data?.agents ?? []} projects={projects} department={department}
          close={() => setEditing(null)} done={reload} outer={act.error}
          webhook={editing !== "new" ? () => webhook(editing, !editing.webhook) : undefined}
          remove={editing !== "new" ? () => { setDeleting(editing); setEditing(null); } : undefined} />
      )}
      {deleting && (
        <Confirm title={`delete ${deleting.name}`} yes={`Delete ${deleting.name}`} onClose={() => setDeleting(null)}
          onYes={async () => { await call("DELETE", `/routines/${deleting.id}`); await reload(); toast(`${deleting.name} deleted.`); }}>
          <p>The routine stops creating tasks{deleting.webhook ? " and its webhook stops working" : ""}. Tasks it created stay.</p>
        </Confirm>
      )}
      {hook && (
        <Modal title={`webhook of ${hook.name}`} onClose={() => setHook(null)} narrow>
          <div className="stack">
            <p>POST to this URL with the header below. The token is shown only now; after this popup closes nobody can see it again.</p>
            <pre className="code" role="status">POST {hook.url}{"\n"}{hook.header}: {hook.token}</pre>
            <div className="row wrap">
              <Button variant="primary" onClick={() => navigator.clipboard?.writeText(hook.token).then(() => toast("Token copied."), () => toast("Copying failed: select the token by hand."))}>Copy token</Button>
              <Button onClick={() => setHook(null)}>Done</Button>
            </div>
          </div>
        </Modal>
      )}
    </Pane>
  );
}

/// Creates or edits a routine in a popup; new ones start disabled. Edit also switches the webhook and deletes.
function RoutineForm(
  { routine, agents, projects, department, close, done, webhook, remove, outer }:
  { routine?: Routine; agents: { id: string; name: string }[]; projects: Project[]; department: string; close: () => void; done: () => unknown; webhook?: () => void; remove?: () => void; outer?: string | null },
) {
  const [f, setF] = useState({
    name: routine?.name ?? "",
    cron: routine?.cron ?? "",
    task_title: routine?.task_title ?? "",
    task_description: routine?.task_description ?? "",
    assignee_agent_id: routine?.assignee_agent_id ?? "",
    project_id: routine?.project_id ?? "",
    overlap: routine?.overlap ?? "skip",
    pass_body: routine?.pass_body ?? false,
  });
  const act = useAction();
  const call = co;
  const submit = () =>
    act.run(() => (routine ? call("PATCH", `/routines/${routine.id}`, f) : call("POST", "/routines", { ...f, department_id: department, enabled: false })), async () => { await done(); close(); });
  const words = cronText(f.cron);
  return (
    <Modal title={routine ? `edit ${routine.name}` : "new routine"} onClose={close}>
      <form className="grid2" onSubmit={(e) => { e.preventDefault(); submit(); }}>
        <Field label="Name"><input value={f.name} onChange={(e) => setF({ ...f, name: e.target.value })} required autoComplete="off" autoFocus /></Field>
        <Field label="Cron" hint={<>
          minute hour day month weekday, server time; empty = only by hand or webhook
          <span className="vio co-block" aria-live="polite">{!f.cron.trim() ? "Runs only by hand or webhook." : words || "Runs as the cron says (no words for this pattern)."}</span>
        </>}>
          <input value={f.cron} onChange={(e) => setF({ ...f, cron: e.target.value })} placeholder="0 7 * * 1-5" autoComplete="off" spellCheck={false} />
        </Field>
        <Field label="Task title"><input value={f.task_title} onChange={(e) => setF({ ...f, task_title: e.target.value })} required autoComplete="off" /></Field>
        <Field label="Agent">
          <select value={f.assignee_agent_id} onChange={(e) => setF({ ...f, assignee_agent_id: e.target.value })}>
            <option value="">nobody</option>
            {agents.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
          </select>
        </Field>
        <div className="full">
          <Field label="Task description"><textarea className="prose" rows={3} value={f.task_description} onChange={(e) => setF({ ...f, task_description: e.target.value })} /></Field>
        </div>
        <Field label="Project">
          <select value={f.project_id} onChange={(e) => setF({ ...f, project_id: e.target.value })}>
            <option value="">none</option>
            {activeProjects(projects, routine?.project_id).map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        </Field>
        <Field label="While the last task is open">
          <select value={f.overlap} onChange={(e) => setF({ ...f, overlap: e.target.value })}>
            <option value="skip">skip</option>
            <option value="queue">queue one more</option>
            <option value="parallel">start another</option>
          </select>
        </Field>
        <div className="full">
          <label className="inline">
            <input type="checkbox" checked={f.pass_body} onChange={(e) => setF({ ...f, pass_body: e.target.checked })} /> Pass the webhook body to the task
          </label>
          <span className="hint co-block">Whoever has the webhook token then writes text the agent reads.</span>
        </div>
        <div className="full"><ErrorLine error={act.error ?? outer ?? null} /></div>
        <FormActions busy={act.busy} save={routine ? "Save" : "Create (disabled until you enable it)"} close={close}>
          {webhook && <Button variant={routine?.webhook ? "danger" : "secondary"} disabled={act.busy} onClick={webhook}>{routine?.webhook ? "Remove webhook" : "Add webhook"}</Button>}
          {remove && <Button variant="danger" className="push" onClick={remove}>Delete routine</Button>}
        </FormActions>
      </form>
    </Modal>
  );
}
