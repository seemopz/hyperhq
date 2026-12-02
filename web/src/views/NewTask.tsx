import { useState } from "react";
import { co, type Agent, type Department, type Goal, type Member, type Project, type Task } from "../api";
import { activeProjects } from "./company/model";
import { href } from "../router";
import { attachAndStart, filesProblem } from "../files";
import { usePoll } from "../poll";
import { splitLabels } from "./Board";
import { Button, ErrorLine, Key, Modal, useAction, useDraft, useToast } from "./common";

/// A provisional title from the description's first line; the assignee's briefing asks it to set a real one (`set_title`).
export function draftTitle(description: string): string {
  const line = description.trim().split("\n")[0].trim();
  if (line.length <= 60) return line;
  const cut = line.slice(0, 60);
  const sp = cut.lastIndexOf(" ");
  return `${sp > 20 ? cut.slice(0, sp) : cut}…`;
}

/// The department a new task lands in: the picked one, else the project's, else the agent
/// assignee's, else the creator's first (the backend's `departments::default_for_task`).
export function landsIn(picked: string, project: Project | undefined, agent: Agent | undefined, mine: string[]): string | undefined {
  return picked || project?.department_id || agent?.department_id || mine[0];
}

/// The New task popup: no title field, the description has the focus; assignee and project small below, the rest folded.
export function NewTask({ project: initial, close }: { project?: string; close: () => void }) {
  const call = co;
  const { data } = usePoll(
    async () => {
      const [agents, members, projects, goals, departments, me] = await Promise.all([
        call("GET", "/agents") as Promise<Agent[]>,
        (call("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
        (call("GET", "/projects") as Promise<Project[]>).catch(() => [] as Project[]),
        (call("GET", "/goals") as Promise<Goal[]>).catch(() => [] as Goal[]),
        call("GET", "/departments") as Promise<Department[]>,
        call("GET", "/me") as Promise<{ departments: string[] }>,
      ]);
      return { agents, members, projects, goals, departments, me };
    },
    0,
    [],
  );
  const [description, setDescription] = useDraft(`newtask`);
  const [assignee, setAssignee] = useState("");
  const [project, setProject] = useState(initial ?? "");
  const [goal, setGoal] = useState("");
  const [department, setDepartment] = useState("");
  const [labels, setLabels] = useState("");
  const [priority, setPriority] = useState("normal");
  const [due, setDue] = useState("");
  const [files, setFiles] = useState<File[]>([]);
  const problem = filesProblem(files);
  const act = useAction();
  const toast = useToast();
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    // Ctrl+Enter submits past the disabled button.
    if (problem) return;
    let created: Task | null = null;
    let started = true;
    // The agent would start before the files are there, so the server starts it after the upload.
    const later = files.length > 0;
    act.run(
      async () => {
        // "a:<id>" is an agent, "u:<id>" a person.
        const [kind, id] = assignee ? [assignee.slice(0, 1), assignee.slice(2)] : ["", ""];
        created = await call("POST", later ? "/tasks?start=later" : "/tasks", {
          title: draftTitle(description),
          description,
          assignee_agent_id: kind === "a" ? id : undefined,
          assignee_user_id: kind === "u" ? id : undefined,
          priority,
          due_ms: due ? new Date(due).getTime() : undefined,
          project_id: project || undefined,
          department_id: department || undefined,
          goal_id: goal || undefined,
          labels: splitLabels(labels),
        });
        // The task exists now: a failure here must not offer to create it again.
        if (later && created) started = await attachAndStart(created.id, files);
      },
      () => {
        setDescription("");
        close();
        toast(started ? "Task created" : "Task created, but not started");
        if (created) location.hash = href({ view: "task", id: created.id });
      },
    );
  };
  const projects = data?.projects ?? [];
  const goals = (data?.goals ?? []).filter((g) => g.status === "active");
  // One department: nothing to tell.
  const lands = data && data.departments.length > 1
    ? landsIn(department, projects.find((p) => p.id === project), data.agents.find((a) => `a:${a.id}` === assignee), data.me.departments)
    : undefined;
  const landsName = data?.departments.find((d) => d.id === lands)?.name;
  return (
    <Modal title="new task" onClose={close}>
      <form className="stack" onSubmit={submit}>
        <label>What should be done?
          <textarea className="prose" rows={6} value={description} onChange={(e) => setDescription(e.target.value)} required autoFocus
            placeholder="Describe the task. The agent that takes it gives it a title."
            onKeyDown={(e) => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) e.currentTarget.form?.requestSubmit(); }} />
        </label>
        <div className="ntmeta">
          <label className="mini">Assignee
            <select value={assignee} onChange={(e) => setAssignee(e.target.value)}>
              <option value="">nobody yet</option>
              <optgroup label="Agents">
                {data?.agents.map((a) => <option key={a.id} value={`a:${a.id}`}>{a.name}</option>)}
              </optgroup>
              <optgroup label="People">
                {data?.members.map((m) => <option key={m.user_id} value={`u:${m.user_id}`}>{m.name}</option>)}
              </optgroup>
            </select>
          </label>
          {activeProjects(projects).length > 0 && (
            <label className="mini">Project
              <select value={project} onChange={(e) => setProject(e.target.value)}>
                <option value="">none</option>
                {activeProjects(projects).map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
              </select>
            </label>
          )}
          {landsName && <span className="row hint">lands in {landsName}</span>}
        </div>
        <label className="mini">Files
          <input type="file" multiple onChange={(e) => setFiles([...(e.target.files ?? [])])} />
        </label>
        <details className="more">
          <summary>More details</summary>
          <div className="grid3">
            <label>Priority
              <select value={priority} onChange={(e) => setPriority(e.target.value)}>
                {["low", "normal", "high", "urgent"].map((p) => <option key={p}>{p}</option>)}
              </select>
            </label>
            <label>Due<input type="datetime-local" value={due} onChange={(e) => setDue(e.target.value)} /></label>
            {(data?.departments.length ?? 0) > 1 && (
              <label>Department
                <select value={department} onChange={(e) => setDepartment(e.target.value)}
                  title="Another department than yours: the task lands in its inbox, without a project of your department.">
                  <option value="">the project's, the assignee's, else mine</option>
                  {data?.departments.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
                </select>
              </label>
            )}
            {goals.length > 0 && (
              <label>Goal
                <select value={goal} onChange={(e) => setGoal(e.target.value)}>
                  <option value="">none</option>
                  {goals.map((g) => <option key={g.id} value={g.id}>{g.title}</option>)}
                </select>
              </label>
            )}
            <label>Labels<input value={labels} onChange={(e) => setLabels(e.target.value)} placeholder="comma separated" /></label>
          </div>
        </details>
        <ErrorLine error={problem ?? act.error} />
        <div className="row wrap">
          <Button variant="primary" type="submit" disabled={act.busy || !description.trim() || !!problem}>Create</Button>
          <Button onClick={close}>Cancel</Button>
          <span className="hint push"><Key k="ctrl+enter" /> creates</span>
        </div>
      </form>
    </Modal>
  );
}
