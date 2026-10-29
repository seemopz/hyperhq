import { useState } from "react";
import { co, type Agent } from "../api";
import { usePoll } from "../poll";
import { ErrorLine, useAction } from "./common";

/// AGENT.md frontmatter as the API sends it (crates/guildhq/src/worker/agents.rs `Front`).
export interface Front {
  name: string;
  description?: string;
  model: string;
  effort?: string | null;
  title?: string | null;
  role?: string | null;
  reports_to?: string | null;
  connectors?: string[];
  skills?: string[];
  secrets?: string[];
  permissions?: Record<string, boolean>;
  limits: { silence_timeout_min: number; max_run_min: number; chat_idle_min: number };
  retry: { mode: "backoff"; notify_after: number } | { mode: "fixed"; attempts: number };
  ask_human: "block" | "assume";
  budget?: { monthly_tokens?: number } | null;
  session?: string | null;
}

export interface Doc {
  front: Front;
  prompt: string;
}

const PERMISSIONS: [string, string, string][] = [
  ["may_push", "Push to git", "Push branches without asking"],
  ["may_push_protected", "Push to protected branches", "main, release and other protected branches"],
  ["may_merge", "Merge pull requests", ""],
  ["may_send_mail", "Send mail", "Mails go out without a draft review"],
  ["may_edit_agents", "Edit agents", "Change other agents' AGENT.md"],
  ["may_delete_data", "Delete data", ""],
  ["may_restart_servers", "Restart servers", ""],
];

const MODELS = ["opus", "sonnet", "haiku"];

/// Empty optional text goes out as null, so the server leaves the key out of AGENT.md.
const opt = (v: string | null | undefined) => (v && v.trim() ? v.trim() : null);

/// Fields for everything in an agent's AGENT.md; saved as one new revision.
export function AgentEditor(
  { slug, agent, doc, base, agents, saved }:
  { slug: string; agent: Agent; doc: Doc; base: number | undefined; agents: Agent[]; saved: () => unknown },
) {
  const call = co(slug);
  const [draft, setDraft] = useState<Doc | null>(null);
  // The revision the draft started from; a newer one makes the save fail instead of undoing it.
  const [from, setFrom] = useState<number | undefined>();
  const act = useAction();
  const lists = usePoll(
    async () => {
      const names = (p: Promise<unknown>) => p.then((l) => (l as { name: string }[]).map((x) => x.name)).catch(() => [] as string[]);
      const [skills, connectors, secrets] = await Promise.all([names(call("GET", "/skills")), names(call("GET", "/connectors")), names(call("GET", "/secrets"))]);
      return { skills, connectors, secrets };
    },
    0,
    [slug],
  ).data;
  const d = draft ?? doc;
  const f = d.front;
  const set = (patch: Partial<Front>) => {
    if (draft === null) setFrom(base);
    setDraft({ ...d, front: { ...f, ...patch } });
  };
  const setPrompt = (prompt: string) => {
    if (draft === null) setFrom(base);
    setDraft({ ...d, prompt });
  };
  const save = () => {
    const front: Front = {
      ...f,
      description: f.description?.trim() ?? "",
      title: opt(f.title),
      reports_to: opt(f.reports_to),
      permissions: Object.fromEntries(Object.entries(f.permissions ?? {}).filter(([, v]) => v)),
      budget: f.budget?.monthly_tokens ? f.budget : null,
    };
    return act.run(() => call("PUT", `/agents/${agent.id}/doc`, { front, prompt: d.prompt, base_revision: from }), async () => {
      await saved();
      setDraft(null);
    });
  };
  const num = (v: string) => Math.max(0, Math.floor(Number(v) || 0));
  const models = [...new Set([...agents.map((a) => a.model), ...MODELS])];

  return (
    <div className="editor">
      <div className="panel">
        <h4>Identity</h4>
        <div className="grid2">
          <label>Name<input value={f.name} onChange={(e) => set({ name: e.target.value })} pattern="[a-z0-9-]+" required />
            <span className="hint">a–z, 0–9 and “-”. People mention it as @{f.name || "name"}.</span>
          </label>
          <label>Title<input value={f.title ?? ""} onChange={(e) => set({ title: e.target.value })} placeholder="e.g. Server Operator" /></label>
        </div>
        <label>Description<input value={f.description ?? ""} onChange={(e) => set({ description: e.target.value })} placeholder="What this agent is for" /></label>
        <div className="field">
          <span>Role</span>
          <Segmented value={f.role ?? ""} options={[["", "none"], ["worker", "worker"], ["reviewer", "reviewer"], ["manager", "manager"]]} onChange={(v) => set({ role: v || null })} />
        </div>
        <label>Reports to
          <select value={f.reports_to ?? ""} onChange={(e) => set({ reports_to: e.target.value })}>
            <option value="">nobody</option>
            {agents.filter((a) => a.id !== agent.id).map((a) => <option key={a.id} value={a.name}>{a.name}</option>)}
          </select>
        </label>
      </div>

      <div className="panel">
        <h4>Model</h4>
        <label>Model
          <input list="agent-models" value={f.model} onChange={(e) => set({ model: e.target.value })} required />
          <datalist id="agent-models">{models.map((m) => <option key={m} value={m} />)}</datalist>
        </label>
        <div className="field">
          <span>Effort</span>
          <Segmented value={f.effort ?? ""} options={[["", "by role"], ["low", "low"], ["medium", "medium"], ["high", "high"], ["xhigh", "xhigh"], ["max", "max"]]} onChange={(v) => set({ effort: v || null })} />
        </div>
        <div className="field">
          <span>Session</span>
          <Segmented value={f.session ?? "fresh"} options={[["fresh", "fresh each run"], ["resume", "resume last"]]} onChange={(v) => set({ session: v === "fresh" ? null : v })} />
        </div>
      </div>

      <div className="panel wide">
        <h4>Instructions</h4>
        <label className="sr-only" htmlFor="agent-prompt">Instructions</label>
        <textarea id="agent-prompt" className="prompt" rows={12} value={d.prompt} onChange={(e) => setPrompt(e.target.value)}
          placeholder="You are … Describe the job, what good work looks like, and when to ask a person." />
        <span className="hint">Appended to Claude Code's system prompt for every run.</span>
      </div>

      <div className="panel">
        <h4>Access</h4>
        <Chips label="Skills" values={f.skills ?? []} options={lists?.skills ?? []} onChange={(skills) => set({ skills })} />
        <Chips label="Connectors" values={f.connectors ?? []} options={lists?.connectors ?? []} onChange={(connectors) => set({ connectors })} />
        <Chips label="Secrets" values={f.secrets ?? []} options={lists?.secrets ?? []} onChange={(secrets) => set({ secrets })} />
      </div>

      <div className="panel">
        <h4>Allowed without asking</h4>
        <div className="toggles">
          {PERMISSIONS.map(([key, text, hint]) => (
            <label key={key} className="toggle">
              <input type="checkbox" role="switch" checked={!!f.permissions?.[key]}
                onChange={(e) => set({ permissions: { ...f.permissions, [key]: e.target.checked } })} />
              <span className="track" aria-hidden="true" />
              <span>{text}{hint && <span className="hint">{hint}</span>}</span>
            </label>
          ))}
        </div>
      </div>

      <div className="panel">
        <h4>Limits</h4>
        <div className="grid3">
          <label>Silence timeout<span className="unit"><input type="number" min={0} value={f.limits.silence_timeout_min} onChange={(e) => set({ limits: { ...f.limits, silence_timeout_min: num(e.target.value) } })} />min</span></label>
          <label>Max run time<span className="unit"><input type="number" min={0} value={f.limits.max_run_min} onChange={(e) => set({ limits: { ...f.limits, max_run_min: num(e.target.value) } })} />min</span></label>
          <label>Chat closes after<span className="unit"><input type="number" min={0} value={f.limits.chat_idle_min} onChange={(e) => set({ limits: { ...f.limits, chat_idle_min: num(e.target.value) } })} />min</span></label>
        </div>
        <span className="hint">0 turns a limit off; for chats 0 means the default of 10 minutes.</span>
        <label>Monthly token budget
          <input type="number" min={1} value={f.budget?.monthly_tokens ?? ""} placeholder="no budget"
            onChange={(e) => set({ budget: e.target.value ? { monthly_tokens: num(e.target.value) } : null })} />
        </label>
      </div>

      <div className="panel">
        <h4>When things go wrong</h4>
        <div className="field">
          <span>Retry failed runs</span>
          <Segmented value={f.retry.mode} options={[["backoff", "with backoff"], ["fixed", "fixed attempts"]]}
            onChange={(mode) => set({ retry: mode === "fixed" ? { mode: "fixed", attempts: 3 } : { mode: "backoff", notify_after: 3 } })} />
        </div>
        {f.retry.mode === "backoff" ? (
          <label>Tell a person every<span className="unit"><input type="number" min={1} value={f.retry.notify_after} onChange={(e) => set({ retry: { mode: "backoff", notify_after: num(e.target.value) } })} />failures</span></label>
        ) : (
          <label>Give up after<span className="unit"><input type="number" min={1} value={f.retry.attempts} onChange={(e) => set({ retry: { mode: "fixed", attempts: num(e.target.value) } })} />attempts</span></label>
        )}
        <div className="field">
          <span>Open questions</span>
          <Segmented value={f.ask_human} options={[["block", "wait for an answer"], ["assume", "assume and go on"]]} onChange={(v) => set({ ask_human: v as Front["ask_human"] })} />
        </div>
      </div>

      {draft && (
        <div className="savebar" role="region" aria-label="Unsaved changes">
          <span>Unsaved changes</span>
          <ErrorLine error={act.error} />
          <span className="spacer" />
          <button className="link" onClick={() => setDraft(null)} disabled={act.busy}>Discard</button>
          <button onClick={save} disabled={act.busy}>Save</button>
        </div>
      )}
    </div>
  );
}

function Segmented({ value, options, onChange }: { value: string; options: [string, string][]; onChange: (v: string) => void }) {
  return (
    <div className="segmented" role="radiogroup">
      {options.map(([v, text]) => (
        <button key={v} type="button" role="radio" aria-checked={value === v} onClick={() => onChange(v)}>{text}</button>
      ))}
    </div>
  );
}

/// Names as removable chips; new ones from the list, or typed (a secret may be set later).
function Chips({ label, values, options, onChange }: { label: string; values: string[]; options: string[]; onChange: (v: string[]) => void }) {
  const [text, setText] = useState("");
  const id = `chips-${label.toLowerCase()}`;
  const add = () => {
    const v = text.trim();
    if (v && !values.includes(v)) onChange([...values, v]);
    setText("");
  };
  return (
    <div className="field">
      <span id={id}>{label}</span>
      <div className="chipbox" aria-labelledby={id}>
        {values.map((v) => (
          <span key={v} className="tag">
            {v}
            <button type="button" aria-label={`Remove ${v}`} onClick={() => onChange(values.filter((x) => x !== v))}>×</button>
          </span>
        ))}
        <input list={`${id}-options`} value={text} placeholder={values.length ? "add…" : `add ${label.toLowerCase()}…`} aria-label={`Add ${label.toLowerCase()}`}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); add(); } }}
          onBlur={add} />
        <datalist id={`${id}-options`}>{options.filter((o) => !values.includes(o)).map((o) => <option key={o} value={o} />)}</datalist>
      </div>
    </div>
  );
}
