import { useState } from "react";
import { co, type Agent, type Member, type Project, type Task } from "../api";
import { useHotkeys } from "../hotkeys";
import { COLUMNS, groupByStatus, label } from "../board";
import { href } from "../router";
import { usePoll } from "../poll";
import { Avatar, Button, ErrorLine, openOnClick, Page, PageHeader, useAction, useShell } from "./common";

export const STATUSES = ["open", "in_progress", "in_review", "blocked", "done", "cancelled"];

export function Board({ slug }: { slug: string }) {
  const call = co(slug);
  const [showCancelled, setShowCancelled] = useState(false);
  const { newTask } = useShell();
  const [project, setProject] = useState("");
  const { data, error, reload } = usePoll(
    async () => {
      const [tasks, agents, members, projects] = await Promise.all([
        call("GET", project ? `/tasks?project_id=${encodeURIComponent(project)}` : "/tasks") as Promise<Task[]>,
        call("GET", "/agents") as Promise<Agent[]>,
        (call("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
        (call("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
      ]);
      return { tasks, agents, members, projects };
    },
    10_000,
    [slug, project],
  );
  const names = new Map(data?.agents.map((a) => [a.id, a.name]));
  const people = new Map(data?.members.map((m) => [m.user_id, m.name]));
  const cols = groupByStatus(data?.tasks ?? [], showCancelled);
  const act = useAction();
  const move = (t: Task, status: string) => act.run(() => call("PATCH", `/tasks/${t.id}`, { status }), reload);
  // Column a dragged card is over, for the drop highlight.
  const [over, setOver] = useState<string | null>(null);
  const drop = (e: React.DragEvent, status: string) => {
    e.preventDefault();
    setOver(null);
    const t = data?.tasks.find((x) => x.id === e.dataTransfer.getData("text/plain"));
    if (t && t.status !== status) move(t, status);
  };
  useHotkeys([{ key: "n", text: "new task", run: () => newTask(project), status: true }]);
  const columns = [...COLUMNS, ...(showCancelled ? ["cancelled"] : [])];
  return (
    <Page kind="list">
      <PageHeader title="Board" meta={data && `${data.tasks.length} tasks`} actions={<>
        {(data?.projects.length ?? 0) > 0 && (
          <select aria-label="Project" value={project} onChange={(e) => setProject(e.target.value)}>
            <option value="">all projects</option>
            {data?.projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        )}
        <label className="inline">
          <input type="checkbox" checked={showCancelled} onChange={(e) => setShowCancelled(e.target.checked)} /> Show cancelled
        </label>
        <Button variant="primary" onClick={() => newTask(project)}>[n] New task</Button>
      </>} />
      <ErrorLine error={error ?? act.error} />
      <div className="board">
        {columns.map((c) => (
          <div key={c} className={over === c ? "column over" : "column"} data-status={c}
            onDragOver={(e) => { e.preventDefault(); setOver(c); }}
            onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node)) setOver(null); }}
            onDrop={(e) => drop(e, c)}>
            <h3>
              <span className="dot" aria-hidden="true" />{label(c)}<span className="count-s">{cols[c]?.length ?? 0}</span>
            </h3>
            {cols[c]?.length === 0 && <p className="drop">No tasks</p>}
            {cols[c]?.map((t) => (
              <article key={t.id} className="task" draggable onDragStart={(e) => e.dataTransfer.setData("text/plain", t.id)}
                onClick={openOnClick(href({ view: "task", slug, id: t.id }))}>
                <a href={href({ view: "task", slug, id: t.id })} className="title" draggable={false}>{t.title}</a>
                <div className="meta">
                  {t.priority !== "normal" && <span className={`prio prio-${t.priority}`}>{t.priority}</span>}
                  {t.held && <span>awaiting approval</span>}
                  {t.due_ms && <span>due {new Date(t.due_ms).toLocaleDateString()}</span>}
                  {t.labels.map((l) => <span key={l} className="tag-s">{l}</span>)}
                  <span className="spacer" />
                  {t.assignee_agent_id && <span className="who-chip" title={names.get(t.assignee_agent_id)}><Avatar name={names.get(t.assignee_agent_id) ?? "agent"} agent size={18} />{names.get(t.assignee_agent_id) ?? "agent"}</span>}
                  {t.assignee_user_id && <span className="who-chip" title={people.get(t.assignee_user_id)}><Avatar name={people.get(t.assignee_user_id) ?? "person"} size={18} />{people.get(t.assignee_user_id) ?? "person"}</span>}
                </div>
              </article>
            ))}
          </div>
        ))}
      </div>
    </Page>
  );
}

/// "a, b,,c " → ["a", "b", "c"]
export const splitLabels = (s: string) => s.split(",").map((l) => l.trim()).filter(Boolean);
