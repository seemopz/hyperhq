import { useState } from "react";
import { co, type Agent, type Goal, type Member, type Project, type Task } from "../api";
import { COLUMNS, groupByStatus, label } from "../board";
import { href } from "../router";
import { usePoll } from "../poll";
import { ErrorLine, useAction } from "./common";

export const STATUSES = ["open", "in_progress", "in_review", "blocked", "done", "cancelled"];

export function Board({ slug }: { slug: string }) {
  const call = co(slug);
  const [showCancelled, setShowCancelled] = useState(false);
  const [project, setProject] = useState("");
  const { data, error, reload } = usePoll(
    async () => {
      const [tasks, agents, members, projects, goals] = await Promise.all([
        call("GET", project ? `/tasks?project_id=${encodeURIComponent(project)}` : "/tasks") as Promise<Task[]>,
        call("GET", "/agents") as Promise<Agent[]>,
        (call("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
        (call("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
        (call("GET", "/goals") as Promise<Goal[]>).catch(() => [] as Goal[]),
      ]);
      return { tasks, agents, members, projects, goals };
    },
    10_000,
    [slug, project],
  );
  const names = new Map(data?.agents.map((a) => [a.id, a.name]));
  const people = new Map(data?.members.map((m) => [m.user_id, m.name]));
  const cols = groupByStatus(data?.tasks ?? [], showCancelled);
  const act = useAction();
  const move = (t: Task, status: string) => act.run(() => call("PATCH", `/tasks/${t.id}`, { status }), reload);
  return (
    <section>
      <div className="row wrap">
        <h2>Board</h2>
        <span className="spacer" />
        {(data?.projects.length ?? 0) > 0 && (
          <select aria-label="Project" value={project} onChange={(e) => setProject(e.target.value)}>
            <option value="">all projects</option>
            {data?.projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        )}
        <label className="inline">
          <input type="checkbox" checked={showCancelled} onChange={(e) => setShowCancelled(e.target.checked)} /> show cancelled
        </label>
      </div>
      <NewTask
        slug={slug}
        agents={data?.agents ?? []}
        members={data?.members ?? []}
        projects={data?.projects ?? []}
        goals={data?.goals ?? []}
        project={project}
        done={reload}
      />
      <ErrorLine error={error ?? act.error} />
      <div className="board">
        {[...COLUMNS, ...(showCancelled ? ["cancelled"] : [])].map((c) => (
          <div key={c} className="column">
            <h3>
              {label(c)} <span className="muted">{cols[c]?.length ?? 0}</span>
            </h3>
            {cols[c]?.map((t) => (
              <article key={t.id} className={`card task p-${t.priority}`}>
                <a href={href({ view: "task", slug, id: t.id })} className="title">{t.title}</a>
                <div className="row wrap small">
                  {t.assignee_agent_id && <span className="muted">@{names.get(t.assignee_agent_id) ?? "agent"}</span>}
                  {t.assignee_user_id && <span className="muted">👤 {people.get(t.assignee_user_id) ?? "person"}</span>}
                  {t.held && <span className="badge">awaiting approval</span>}
                  {t.due_ms && <span className="muted">due {new Date(t.due_ms).toLocaleDateString()}</span>}
                  {t.priority !== "normal" && <span className="badge">{t.priority}</span>}
                  {t.labels.map((l) => (
                    <span key={l} className="badge label">{l}</span>
                  ))}
                </div>
                <select aria-label={`Status of ${t.title}`} value={t.status} onChange={(e) => move(t, e.target.value)}>
                  {STATUSES.map((s) => (
                    <option key={s} value={s}>{label(s)}</option>
                  ))}
                </select>
              </article>
            ))}
          </div>
        ))}
      </div>
    </section>
  );
}

function NewTask(
  { slug, agents, members, projects, goals, project: filtered, done }:
  { slug: string; agents: Agent[]; members: Member[]; projects: Project[]; goals: Goal[]; project: string; done: () => void },
) {
  const [open, setOpen] = useState(false);
  const [project, setProject] = useState(filtered);
  const [goal, setGoal] = useState("");
  const [labels, setLabels] = useState("");
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [assignee, setAssignee] = useState("");
  const [priority, setPriority] = useState("normal");
  const [due, setDue] = useState("");
  const act = useAction();
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(
      () => {
        // "a:<id>" is an agent, "u:<id>" a person.
        const [kind, id] = assignee ? [assignee.slice(0, 1), assignee.slice(2)] : ["", ""];
        return co(slug)("POST", "/tasks", {
          title,
          description,
          assignee_agent_id: kind === "a" ? id : undefined,
          assignee_user_id: kind === "u" ? id : undefined,
          priority,
          due_ms: due ? new Date(due).getTime() : undefined,
          project_id: project || undefined,
          goal_id: goal || undefined,
          labels: splitLabels(labels),
        });
      },
      () => {
        setTitle("");
        setDescription("");
        setLabels("");
        setOpen(false);
        done();
      },
    );
  };
  if (!open) return <button onClick={() => { setProject(filtered); setOpen(true); }}>New task</button>;
  return (
    <form className="card form" onSubmit={submit}>
      <label>Title<input value={title} onChange={(e) => setTitle(e.target.value)} required autoFocus /></label>
      <label>Description<textarea value={description} onChange={(e) => setDescription(e.target.value)} rows={4} /></label>
      <div className="row wrap">
        <label>Assignee
          <select value={assignee} onChange={(e) => setAssignee(e.target.value)}>
            <option value="">nobody yet</option>
            <optgroup label="Agents">
              {agents.map((a) => (
                <option key={a.id} value={`a:${a.id}`}>{a.name}</option>
              ))}
            </optgroup>
            <optgroup label="People">
              {members.map((m) => (
                <option key={m.user_id} value={`u:${m.user_id}`}>{m.name}</option>
              ))}
            </optgroup>
          </select>
        </label>
        <label>Due
          <input type="datetime-local" value={due} onChange={(e) => setDue(e.target.value)} />
        </label>
        <label>Priority
          <select value={priority} onChange={(e) => setPriority(e.target.value)}>
            {["low", "normal", "high", "urgent"].map((p) => (
              <option key={p}>{p}</option>
            ))}
          </select>
        </label>
      </div>
      <div className="row wrap">
        {projects.length > 0 && (
          <label>Project
            <select value={project} onChange={(e) => setProject(e.target.value)}>
              <option value="">none</option>
              {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
            </select>
          </label>
        )}
        {goals.length > 0 && (
          <label>Goal
            <select value={goal} onChange={(e) => setGoal(e.target.value)}>
              <option value="">none</option>
              {goals.filter((g) => g.status === "active").map((g) => <option key={g.id} value={g.id}>{g.title}</option>)}
            </select>
          </label>
        )}
        <label>Labels
          <input value={labels} onChange={(e) => setLabels(e.target.value)} placeholder="comma separated" />
        </label>
      </div>
      <ErrorLine error={act.error} />
      <div className="row">
        <button type="submit" disabled={act.busy}>Create</button>
        <button type="button" className="link" onClick={() => setOpen(false)}>Cancel</button>
      </div>
    </form>
  );
}

/// "a, b,,c " → ["a", "b", "c"]
export const splitLabels = (s: string) => s.split(",").map((l) => l.trim()).filter(Boolean);
