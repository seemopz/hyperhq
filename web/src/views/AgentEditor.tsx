import { useCallback, useState, type ReactNode } from "react";
import { co, type Agent } from "../api";
import { usePoll } from "../poll";
import { Pane, SaveBar, useAction, useDraft, usePhone, useShell } from "./common";
import "./Agents.css";

/// AGENT.md frontmatter as the API sends it (crates/hyperhq/src/worker/agents.rs `Front`).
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
export const NAME = /^[a-z0-9-]+$/;

/// Empty optional text goes out as null, so the server leaves the key out of AGENT.md.
const opt = (v: string | null | undefined) => (v && v.trim() ? v.trim() : null);
const many = (n: number, w: string) => `${n} ${w}${n === 1 ? "" : "s"}`;

/// useDraft for a value that is not text: kept as JSON, null forgets it.
export function useJsonDraft<T>(key: string): [T | null, (v: T | null) => void] {
  const [raw, set] = useDraft(key);
  const put = useCallback((v: T | null) => set(v === null ? "" : JSON.stringify(v)), [set]);
  return [raw ? (JSON.parse(raw) as T) : null, put];
}

/// The editor's one-line summaries of the folded panes (phones show them closed).
export function summaries(f: Front) {
  const allowed = PERMISSIONS.filter(([k]) => f.permissions?.[k]).length;
  return {
    access: `${many(f.skills?.length ?? 0, "skill")} · ${many(f.connectors?.length ?? 0, "connector")} · ${many(f.secrets?.length ?? 0, "secret")}`,
    allowed: `${allowed} of ${PERMISSIONS.length} allowed`,
    limits: `${f.limits.max_run_min ? `${f.limits.max_run_min} min per run` : "no run limit"} · ${f.budget?.monthly_tokens ? `${f.budget.monthly_tokens.toLocaleString()} tokens a month` : "no budget"}`,
    wrong: `retry ${f.retry.mode === "fixed" ? `${f.retry.attempts} times` : "with backoff"} · ${f.ask_human === "block" ? "waits for answers" : "assumes and goes on"}`,
  };
}

/// Panes for everything in an agent's AGENT.md; saved as one new revision. The draft (with the revision it
/// started from) lives in useDraft, so switching tabs or a reload keeps it.
export function AgentEditor(
  { slug, agent, doc, base, agents, saved }:
  { slug: string; agent: Agent; doc: Doc; base: number | undefined; agents: Agent[]; saved: () => unknown },
) {
  const call = co(slug);
  const viewer = useShell().role === "viewer";
  // `from`: the revision the draft started from; a newer one makes the save fail instead of undoing it.
  const [draft, setDraft] = useJsonDraft<{ doc: Doc; from: number | undefined }>(`agent-doc:${slug}:${agent.id}`);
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
  const d = draft?.doc ?? doc;
  const f = d.front;
  const change = (next: Doc) => setDraft({ doc: next, from: draft ? draft.from : base });
  const set = (patch: Partial<Front>) => change({ ...d, front: { ...f, ...patch } });
  const invalid = !NAME.test(f.name) ? "Enter a name with a–z, 0–9 or “-”." : !f.model.trim() ? "Enter a model." : null;
  const save = () => {
    if (invalid) return;
    const front: Front = {
      ...f,
      description: f.description?.trim() ?? "",
      title: opt(f.title),
      reports_to: opt(f.reports_to),
      permissions: Object.fromEntries(Object.entries(f.permissions ?? {}).filter(([, v]) => v)),
      budget: f.budget?.monthly_tokens ? f.budget : null,
    };
    return act.run(() => call("PUT", `/agents/${agent.id}/doc`, { front, prompt: d.prompt, base_revision: draft?.from }), async () => {
      setDraft(null);
      await saved();
    });
  };
  const num = (v: string) => Math.max(0, Math.floor(Number(v) || 0));
  const models = [...new Set([...agents.map((a) => a.model), ...MODELS])];
  const sum = summaries(f);
  const number = (label: string, value: number | "", min: number, onChange: (v: string) => void, placeholder?: string) => (
    <label>{label}
      <input type="number" min={min} step={1} inputMode="numeric" value={value} placeholder={placeholder} onChange={(e) => onChange(e.target.value)} />
    </label>
  );

  return (
    // A disabled fieldset makes every control read-only for viewers in one place.
    <fieldset className="ag-grid" disabled={viewer}>
      <Pane name="identity" title="identity" className="half">
        <label>Name<input value={f.name} onChange={(e) => set({ name: e.target.value })} aria-invalid={!NAME.test(f.name)} autoComplete="off" spellCheck={false} />
          <span className="hint">a–z, 0–9 and “-”. People mention it as @{f.name || "name"}.</span>
        </label>
        <label>Title<input value={f.title ?? ""} onChange={(e) => set({ title: e.target.value })} placeholder="e.g. Server Operator" /></label>
        <label>Description<textarea className="ag-prose" rows={2} value={f.description ?? ""} onChange={(e) => set({ description: e.target.value })} placeholder="What this agent is for" /></label>
        <Segmented label="Role" value={f.role ?? ""} options={[["", "none"], ["worker", "worker"], ["reviewer", "reviewer"], ["manager", "manager"]]} onChange={(v) => set({ role: v || null })} />
        <label>Reports to
          <select value={f.reports_to ?? ""} onChange={(e) => set({ reports_to: e.target.value })}>
            <option value="">nobody</option>
            {agents.filter((a) => a.id !== agent.id).map((a) => <option key={a.id} value={a.name}>{a.name}</option>)}
          </select>
        </label>
      </Pane>

      <Pane name="model" title="model" className="half">
        <label>Model
          <input list="agent-models" value={f.model} onChange={(e) => set({ model: e.target.value })} aria-invalid={!f.model.trim()} autoComplete="off" />
          <datalist id="agent-models">{models.map((m) => <option key={m} value={m} />)}</datalist>
        </label>
        <Segmented label="Effort" value={f.effort ?? ""} options={[["", "by role"], ["low", "low"], ["medium", "medium"], ["high", "high"], ["xhigh", "xhigh"], ["max", "max"]]} onChange={(v) => set({ effort: v || null })} />
        <Segmented label="Session" value={f.session ?? "fresh"} options={[["fresh", "fresh each run"], ["resume", "resume last"]]} onChange={(v) => set({ session: v === "fresh" ? null : v })} />
      </Pane>

      <Pane name="instructions" title="instructions" className="full">
        <textarea className="ag-prose ag-instr" rows={10} value={d.prompt} aria-label="Instructions" onChange={(e) => change({ ...d, prompt: e.target.value })}
          placeholder="You are … Describe the job, what good work looks like, and when to ask a person." />
        <span className="hint">Appended to Claude Code's system prompt for every run.</span>
      </Pane>

      <Pane name="access" title="access" className="half">
        <Fold summary={sum.access}>
          <Chips label="Skills" values={f.skills ?? []} options={lists?.skills ?? []} onChange={(skills) => set({ skills })} />
          <Chips label="Connectors" values={f.connectors ?? []} options={lists?.connectors ?? []} onChange={(connectors) => set({ connectors })} />
          <Chips label="Secrets" values={f.secrets ?? []} options={lists?.secrets ?? []} onChange={(secrets) => set({ secrets })} />
          <span className="hint">Type a name and press enter. A secret may be set later.</span>
        </Fold>
      </Pane>

      <Pane name="allowed" title="allowed without asking" className="half">
        <Fold summary={sum.allowed}>
          {PERMISSIONS.map(([key, text, hint]) => (
            <label key={key} className="inline ag-switch">
              <input type="checkbox" checked={!!f.permissions?.[key]} onChange={(e) => set({ permissions: { ...f.permissions, [key]: e.target.checked } })} />
              <span>{text}{hint && <span className="hint">{hint}</span>}</span>
            </label>
          ))}
        </Fold>
      </Pane>

      <Pane name="limits" title="limits" className="half">
        <Fold summary={sum.limits} className="grid2">
          {number("Silence timeout (min)", f.limits.silence_timeout_min, 0, (v) => set({ limits: { ...f.limits, silence_timeout_min: num(v) } }))}
          {number("Max run time (min)", f.limits.max_run_min, 0, (v) => set({ limits: { ...f.limits, max_run_min: num(v) } }))}
          {number("Chat closes after (min)", f.limits.chat_idle_min, 0, (v) => set({ limits: { ...f.limits, chat_idle_min: num(v) } }))}
          {number("Monthly token budget", f.budget?.monthly_tokens ?? "", 1, (v) => set({ budget: v ? { monthly_tokens: num(v) } : null }), "no budget")}
          <p className="hint full">0 turns a limit off; for chats 0 means the default of 10 minutes. An empty budget means no budget.</p>
        </Fold>
      </Pane>

      <Pane name="wrong" title="when things go wrong" className="half">
        <Fold summary={sum.wrong}>
          <Segmented label="Retry failed runs" value={f.retry.mode} options={[["backoff", "with backoff"], ["fixed", "fixed attempts"]]}
            onChange={(mode) => set({ retry: mode === "fixed" ? { mode: "fixed", attempts: 3 } : { mode: "backoff", notify_after: 3 } })} />
          {f.retry.mode === "backoff"
            ? number("Tell a person every N failures", f.retry.notify_after, 1, (v) => set({ retry: { mode: "backoff", notify_after: Math.max(1, num(v)) } }))
            : number("Give up after N attempts", f.retry.attempts, 1, (v) => set({ retry: { mode: "fixed", attempts: Math.max(1, num(v)) } }))}
          <Segmented label="Open questions" value={f.ask_human} options={[["block", "wait for an answer"], ["assume", "assume and go on"]]} onChange={(v) => set({ ask_human: v as Front["ask_human"] })} />
        </Fold>
      </Pane>

      {viewer && <p className="muted full">Viewers can read only: an admin or member changes agents.</p>}
      {draft && !viewer && (
        <div className="full ag-save">
          <SaveBar busy={act.busy} error={invalid ?? act.error} onSave={save} onDiscard={() => setDraft(null)} />
        </div>
      )}
    </fieldset>
  );
}

/// Open on wide screens (summary hidden), closed on phones until tapped.
function Fold({ summary, className, children }: { summary: string; className?: string; children: ReactNode }) {
  const phone = usePhone();
  return (
    <details className="ag-fold" open={!phone}>
      <summary>{summary}</summary>
      <div className={className ?? "stack"}>{children}</div>
    </details>
  );
}

/// One choice as a radio group: the label names it, arrow keys move the choice, one tab stop.
export function Segmented({ label, value, options, onChange }: { label: string; value: string; options: [string, string][]; onChange: (v: string) => void }) {
  const id = `seg-${label.toLowerCase().replace(/\W+/g, "-")}`;
  const at = Math.max(0, options.findIndex(([v]) => v === value));
  const key = (e: React.KeyboardEvent<HTMLDivElement>) => {
    const dir = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
    if (!dir) return;
    e.preventDefault();
    const next = (at + dir + options.length) % options.length;
    onChange(options[next][0]);
    (e.currentTarget.children[next] as HTMLElement | undefined)?.focus();
  };
  return (
    <div className="field">
      <span id={id}>{label}</span>
      <div className="segmented" role="radiogroup" aria-labelledby={id} onKeyDown={key}>
        {options.map(([v, text], i) => (
          <button key={v} type="button" role="radio" aria-checked={i === at} tabIndex={i === at ? 0 : -1} onClick={() => onChange(v)}>{text}</button>
        ))}
      </div>
    </div>
  );
}

/// Names as removable chips; new ones from the list, or typed.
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
      <div className="ag-chips" role="group" aria-labelledby={id}>
        {values.map((v) => (
          <span key={v} className="chip vio">
            {v}
            <button type="button" className="ag-x" aria-label={`Remove ${v}`} onClick={() => onChange(values.filter((x) => x !== v))}>×</button>
          </span>
        ))}
        <input list={`${id}-options`} value={text} placeholder="add…" aria-label={`Add to ${label.toLowerCase()}`} autoComplete="off"
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); add(); } }}
          onBlur={add} />
        <datalist id={`${id}-options`}>{options.filter((o) => !values.includes(o)).map((o) => <option key={o} value={o} />)}</datalist>
      </div>
    </div>
  );
}
