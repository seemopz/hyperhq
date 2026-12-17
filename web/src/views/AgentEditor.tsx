import { useCallback, useState, type ReactNode } from "react";
import { co, type Agent, type Department } from "../api";
import { usePoll } from "../poll";
import { Button, ErrorLine, hasDraft, Pane, SaveBar, useAction, useDraft, usePhone, useShell, useToast } from "./common";
import { accessList, grantable, type Access, type Gate, type Grant, type Secret } from "./company/model";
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
  permission_mode?: "manual" | "auto" | "bypass";
  budget?: { monthly_tokens?: number } | null;
  session?: string | null;
  avatar?: string | null;
}

export interface Doc {
  front: Front;
  prompt: string;
}

/// Right, label, and what it changes: the server's rules are `agents::permission_rules` and, for
/// may_edit_agents, `mcp::propose_agent_change`; docs/manual.md "Rights" says the same.
const PERMISSIONS: [string, string, string][] = [
  ["may_push", "Push to git", "Off: git push is refused. On: allowed; force pushes still ask."],
  ["may_push_protected", "Force push", "Off: git push --force asks you. On: allowed (needs Push to git)."],
  ["may_merge", "Merge pull requests", "Off: git merge and gh pr merge are refused and GITHUB_TOKEN cannot merge. On: allowed, with the full token."],
  ["may_send_mail", "Mail from the shell", "Off: sendmail, mail and mutt ask you. On: allowed. Mail through HyperHQ is always a draft you send."],
  ["may_edit_agents", "Edit agents", "Off: agent changes come to you as proposals. On: it may change itself and its direct reports, never beyond its own rights."],
  ["may_delete_data", "Delete files", "Off: rm -r and rm -rf ask you. On: allowed."],
  ["may_restart_servers", "Restart servers", "Off: systemctl restart or stop, reboot and shutdown ask you. On: allowed."],
];

/// How the permission mode changes what the rights above mean.
const MODE_NOTE: Record<string, string> = {
  manual: "Manual: every command that is not read-only asks you anyway; a right only lifts its own rule.",
  auto: "Rights match how a command starts; a script can get around them. Auto mode's own checks come on top.",
  bypass: "Bypass: nothing asks. What asks you above runs unasked; refusals stay.",
};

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
export function summaries(f: Front, secrets = f.secrets?.length ?? 0) {
  const allowed = PERMISSIONS.filter(([k]) => f.permissions?.[k]).length;
  return {
    access: `${many(f.skills?.length ?? 0, "skill")} · ${many(f.connectors?.length ?? 0, "connector")} · ${many(secrets, "secret")}`,
    allowed: `${f.permission_mode ?? "auto"} mode · ${allowed} of ${PERMISSIONS.length} allowed`,
    limits: `${f.limits.max_run_min ? `${f.limits.max_run_min} min per run` : "no run limit"} · ${f.budget?.monthly_tokens ? `${f.budget.monthly_tokens.toLocaleString()} tokens a month` : "no budget"}`,
    wrong: `retry ${f.retry.mode === "fixed" ? `${f.retry.attempts} times` : "with backoff"} · ${f.ask_human === "block" ? "waits for answers" : "assumes and goes on"}`,
  };
}

/// Panes for everything in an agent's AGENT.md; saved as one new revision. The draft (with the revision it
/// started from) lives in useDraft, so switching tabs or a reload keeps it.
export function AgentEditor(
  { agent, doc, base, agents, saved }:
  { agent: Agent; doc: Doc; base: number | undefined; agents: Agent[]; saved: () => unknown },
) {
  const call = co;
  // `from`: the revision the draft started from; a newer one makes the save fail instead of undoing it.
  const [draft, setDraft] = useJsonDraft<{ doc: Doc; from: number | undefined }>(`agent-doc:${agent.id}`);
  const act = useAction();
  const lists = usePoll(
    async () => {
      const names = (p: Promise<unknown>) => p.then((l) => (l as { name: string }[]).map((x) => x.name)).catch(() => [] as string[]);
      const [skills, connectors] = await Promise.all([names(call("GET", "/skills")), names(call("GET", "/connectors"))]);
      return { skills, connectors };
    },
    0,
    [],
  ).data;
  const admin = useShell().role === "admin";
  const toast = useToast();
  const grants = usePoll(
    async () => {
      // Secrets and gates only feed the admin's add list; anyone may read the grants.
      const [grants, departments, secrets, gates] = await Promise.all([
        call("GET", "/grants") as Promise<Grant[]>,
        call("GET", "/departments") as Promise<Department[]>,
        admin ? (call("GET", "/secrets") as Promise<Secret[]>).catch(() => [] as Secret[]) : [],
        admin ? (call("GET", "/gates") as Promise<Gate[]>).catch(() => [] as Gate[]) : [],
      ]);
      return { grants, departments, secrets, gates };
    },
    0,
    [agent.id, admin],
  );
  const access = grants.data && accessList(grants.data.grants, agent, grants.data.departments);
  const granting = useAction();
  const grant = (method: "PUT" | "DELETE", name: string) => {
    // Removing makes a new revision, and saving an older draft could take a new grant away again.
    if (hasDraft(`agent-doc:${agent.id}`) || hasDraft(`agent-md:${agent.id}`)) return toast("Save or discard your AGENT.md edits first.");
    return granting.run(
      () => call(method, `/grants/agent/${encodeURIComponent(agent.id)}/secret/${encodeURIComponent(name)}`),
      () => Promise.all([grants.reload(), saved()]),
    );
  };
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
  const sum = summaries(f, access?.length);
  const number = (label: string, value: number | "", min: number, onChange: (v: string) => void, placeholder?: string) => (
    <label>{label}
      <input type="number" min={min} step={1} inputMode="numeric" value={value} placeholder={placeholder} onChange={(e) => onChange(e.target.value)} />
    </label>
  );

  return (
    <fieldset className="ag-grid">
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
        <Segmented label="Session" value={f.session ?? "resume"} options={[["resume", "resume last"], ["fresh", "fresh each run"]]} onChange={(v) => set({ session: v === "resume" ? null : v })} />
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
          <span className="hint">Type a name and press enter.</span>
          <SecretAccess
            access={access} listed={f.secrets ?? []} personal={!!agent.owner_user_id} busy={granting.busy}
            free={admin ? (grants.data?.secrets ?? []).map((s) => s.name).filter((n) => grantable(n, grants.data!.gates) && !access?.some((x) => x.name === n && x.direct)) : null}
            error={grants.error ?? granting.error} grant={grant} drop={(name) => set({ secrets: (f.secrets ?? []).filter((n) => n !== name) })}
          />
        </Fold>
      </Pane>

      <Pane name="allowed" title="allowed without asking" className="half">
        <Fold summary={sum.allowed}>
          <Segmented label="Permission mode" value={f.permission_mode ?? "auto"} options={[["manual", "manual"], ["auto", "auto"], ["bypass", "bypass"]]} onChange={(v) => set({ permission_mode: v as Front["permission_mode"] })} />
          {f.permission_mode === "bypass" && <span className="hint">No questions and no checks: only the sandbox, refused rights and credentials limit this agent. Remote hosts are not sandboxed.</span>}
          {PERMISSIONS.map(([key, text, hint]) => (
            <label key={key} className="inline ag-switch">
              <input type="checkbox" checked={!!f.permissions?.[key]} onChange={(e) => set({ permissions: { ...f.permissions, [key]: e.target.checked } })} />
              <span>{text}{hint && <span className="hint">{hint}</span>}</span>
            </label>
          ))}
          <p className="hint">{MODE_NOTE[f.permission_mode ?? "auto"]}</p>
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

      {draft && (
        <div className="full ag-save">
          <SaveBar busy={act.busy} error={invalid ?? act.error} onSave={save} onDiscard={() => setDraft(null)} />
        </div>
      )}
    </fieldset>
  );
}

/// Every secret the agent can reach and why. `free`: what an admin may give it directly (null: not an admin).
/// `access` is null until the grants loaded, so nothing is called "not granted" too early.
export function SecretAccess(
  { access, listed, personal, free, busy, error, grant, drop }:
  { access: Access[] | null; listed: string[]; personal: boolean; free: string[] | null; busy: boolean; error: string | null; grant: (method: "PUT" | "DELETE", name: string) => unknown; drop: (name: string) => void },
) {
  const unreached = access ? listed.filter((n) => !access.some((a) => a.name === n)) : [];
  return (
    <div className="field" role="group" aria-label="Secrets">
      <span>Secrets</span>
      <ErrorLine error={error} />
      {access?.length === 0 && unreached.length === 0 && <span className="muted">No secret reaches this agent.</span>}
      {access?.map((a) => (
        <div key={a.name} className="row wrap ag-line">
          <span className="fill break"><span className="vio">{a.name}</span> <span className="muted">{a.conditions.join("; ")}</span></span>
          {free && a.direct && <Button size="sm" disabled={busy} aria-label={`Remove direct grant of ${a.name}`} onClick={() => grant("DELETE", a.name)}>Remove direct</Button>}
        </div>
      ))}
      {unreached.map((n) => (
        <div key={n} className="row wrap ag-line">
          <span className="fill break"><span className="vio">{n}</span> <span className="warn">listed, not granted</span></span>
          <Button size="sm" aria-label={`Drop ${n} from the list`} onClick={() => drop(n)}>Drop from list</Button>
        </div>
      ))}
      {free && free.length > 0 && (
        <select aria-label="Give this agent a secret" value="" disabled={busy} onChange={(e) => grant("PUT", e.target.value)}>
          <option value="">give a secret…</option>
          {free.map((n) => <option key={n} value={n}>{n}</option>)}
        </select>
      )}
      <span className="hint">
        {personal ? "A personal agent gets only secrets given to it directly." : "Secrets also arrive when given to everyone or to its department."}
        {free ? " Giving and removing saves at once." : " Admins give and remove them."}
      </span>
    </div>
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
export function Segmented({ label, hideLabel, value, options, onChange }: { label: string; hideLabel?: boolean; value: string; options: [string, string][]; onChange: (v: string) => void }) {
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
      <span id={id} className={hideLabel ? "sr" : undefined}>{label}</span>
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
