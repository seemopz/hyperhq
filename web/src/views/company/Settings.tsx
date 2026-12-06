import { useState } from "react";
import { co } from "../../api";
import { ErrorLine, Field, SaveBar, useAction } from "../common";
import { NotAllowed, SectionPane } from "./parts";

type Switch = [key: string, text: string, hint: string];
const GROUPS: [string, Switch[]][] = [
  ["review and approval", [
    ["review_before_delivery", "Agents' tasks for people wait for the department lead's approval", "The lead of the task's department lets each task through, or rejects it, in the inbox."],
    ["review_after_completion", "The agent that asked for a task checks it when a person finishes it", "It reviews the result and reopens the task if something is missing."],
    ["plan_approval", "Manager agents propose plans of sub-tasks for approval", "The plan waits in the inbox; its sub-tasks start once it is approved."],
  ]],
  ["sections", [
    ["documents", "Documents", "Off: Docs leaves the nav for everyone in this company; pages are kept."],
    ["board", "Board", "Off: the board leaves the nav; tasks stay reachable from the inbox and chats."],
  ]],
  ["personal agents", [
    ["personal_agents", "People may create personal agents from approved templates", "Which templates: on the Agents page, under template sources, switch “personal” on."],
  ]],
];

const NEEDS_VALUE = ["agent_language", "git_author_name", "git_author_email"];

/// Company-wide settings (spec §4, §12), grouped; every change waits for one Save in the save bar. Projects can override some.
export function Settings(
  { values, error, agents, done }:
  { values: Record<string, string> | null; error: string | null; agents: { name: string }[]; done: () => unknown },
) {
  const bar = useAction();
  const [draft, setDraft] = useState<Record<string, string>>({});
  if (!values) return <SectionPane title="settings">{error === "not allowed" ? <NotAllowed what="Settings" /> : <ErrorLine error={error} />}</SectionPane>;
  const val = (k: string) => draft[k] ?? values[k] ?? "";
  const put = (k: string, v: string) => setDraft({ ...draft, [k]: v });
  // An empty language or git author is never saved.
  const changed = Object.entries(draft).filter(([k, v]) => v !== values[k] && (!NEEDS_VALUE.includes(k) || v.trim()));
  const save = () => bar.run(async () => { for (const [k, v] of changed) await co("PUT", `/settings/${k}`, { value: v }); }, async () => { await done(); setDraft({}); });
  const gate = val("review_gate");
  const known = agents.some((a) => [`agent:${a.name}`, `agent:${a.name}+human`].includes(gate));
  const sw = ([key, text, hint]: Switch) => (
    <div key={key} className="stack gap2">
      <label className="inline"><input type="checkbox" checked={val(key) === "on"} onChange={(e) => put(key, e.target.checked ? "on" : "off")} /> {text}</label>
      <span className="hint co-sethint">{hint}</span>
    </div>
  );
  return (
    <SectionPane title="settings" className="flush">
      <form onSubmit={(e) => { e.preventDefault(); save(); }}>
        {GROUPS.map(([title, list], i) => (
          <section key={title} className="co-line stack">
            <h2 className="muted">{title}</h2>
            {list.map(sw)}
            {i === 0 && (
              <Field label="Review before done" hint="Who checks a task before it counts as done. Projects can set their own.">
                <select value={gate} onChange={(e) => put("review_gate", e.target.value)}>
                  <option value="none">no review</option>
                  <option value="human">by a person</option>
                  {agents.map((a) => <option key={a.name} value={`agent:${a.name}`}>by agent {a.name}</option>)}
                  {agents.map((a) => <option key={`${a.name}+`} value={`agent:${a.name}+human`}>by agent {a.name}, then a person</option>)}
                  {gate.startsWith("agent:") && !known && <option value={gate}>{gate} (missing: people review)</option>}
                </select>
              </Field>
            )}
            {i === 0 && (
              <Field label="Notices about sub-tasks" hint="With the coordinating agent, it looks into failing or unfinished sub-tasks, and you get its summary at the end. Questions, approvals and blocked tasks still reach people at once. Projects can set their own.">
                <select value={val("subtask_notices")} onChange={(e) => put("subtask_notices", e.target.value)}>
                  <option value="all">to people</option>
                  <option value="lead">to the coordinating agent</option>
                </select>
              </Field>
            )}
            {i === 2 && val("personal_agents") === "on" && (
              <div className="grid2">
                <Field label="Personal agents per person">
                  <input type="number" min={0} step={1} inputMode="numeric" value={val("personal_agents_per_person")} onChange={(e) => put("personal_agents_per_person", e.target.value)} />
                </Field>
                <Field label="Monthly tokens per personal agent">
                  <input type="number" min={1} step={1} inputMode="numeric" value={val("personal_agent_monthly_tokens")} onChange={(e) => put("personal_agent_monthly_tokens", e.target.value)} />
                </Field>
              </div>
            )}
          </section>
        ))}
        <section className="co-line stack">
          <h2 className="muted">language</h2>
          <Field label="Language of agents' texts for people" hint="Tasks, questions and mails that agents write for people.">
            <input value={val("agent_language")} placeholder="en" onChange={(e) => put("agent_language", e.target.value)} autoComplete="off" />
          </Field>
        </section>
        <section className="co-line stack">
          <h2 className="muted">git</h2>
          <p className="hint co-sethint">Who agents' commits are by. {"{agent}"} becomes the agent's name. Projects can set their own.</p>
          <div className="grid2">
            <Field label="Commit author name">
              <input value={val("git_author_name")} placeholder="{agent}" onChange={(e) => put("git_author_name", e.target.value)} autoComplete="off" />
            </Field>
            <Field label="Commit author e-mail">
              <input value={val("git_author_email")} placeholder="{agent}@hyperhq.invalid" onChange={(e) => put("git_author_email", e.target.value)} autoComplete="off" spellCheck={false} />
            </Field>
          </div>
        </section>
      </form>
      {changed.length > 0 && <SaveBar busy={bar.busy} error={bar.error} onSave={save} onDiscard={() => setDraft({})} />}
    </SectionPane>
  );
}
