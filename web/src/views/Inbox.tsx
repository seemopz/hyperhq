import { useEffect, useRef, useState } from "react";
import { co, type Agent, type Choices, type InboxItem, type Task } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { useHotkeys } from "../hotkeys";
import { inMine } from "../board";
import { Avatar, Button, Empty, ErrorLine, Key, Pane, useAction, useDraft, usePhone, useShell, useToast, when } from "./common";

interface Approval { id: string; task_id: string; agent: string; tool_name: string; input: Record<string, unknown>; status: string; created_ms: number; blocked_by?: string | null; sudo?: Sudo | null }
/// Set by the server only for a real sudo request; the tool name alone proves nothing.
interface Sudo { runner: string; run_as: string; reason: string; decidable: boolean }
interface PlanStep { title: string; description: string; assignee_agent_id: string | null; assignee_user_id: string | null; after: number[] }
interface Plan { id: string; task_id: string; task_title: string; agent: string; summary: string; steps: PlanStep[]; status: string; created_ms: number }
interface GateRequest { id: string; gate: string; task_id: string; action: string; detail: string; state: string; decidable: boolean; created_ms: number }
interface Mail { id: string; task_id: string; to: string[]; subject: string; body: string; status: string; error: string | null; created_ms: number }
interface Proposal { id: string; from: string; target: string | null; new_agent?: string | null; agent_md: string; reason: string; status: string; grants?: string[] }

/// One thing waiting for a person, whatever its source: the list and the detail only know this shape.
export interface Entry {
  id: string;
  kind: string;
  label: string;
  /// The agent it comes from; null where the API does not say (mail drafts, gates) or nobody sent it (notices).
  from: string | null;
  ms: number;
  title: string;
  task: string | null;
  body?: string;
  code?: string;
  steps?: PlanStep[];
  error?: string | null;
  /// What deciding yes does beyond what the entry says.
  warn?: string;
  md?: string;
  /// An optional reason goes with the decision.
  reason?: boolean;
  yes?: string;
  no?: string;
  /// Why there is nothing to decide here.
  note?: string;
  /// Addressed to this person: shown whatever department its task is in.
  personal?: boolean;
  /// Sends the decision; `yes` picks the yes or the no verb.
  decide?: (yes: boolean, reason: string) => Promise<unknown>;
  /// A question's options, and what answers it with the label of one.
  choices?: Choices;
  answer?: (label: string) => Promise<unknown>;
}

/// Answers the open question on a task with one of its options: a comment by the person, like any other answer.
export const answerWith = (call: Call, task: string, label: string) =>
  call("POST", `/tasks/${task}/comments`, { body: `Answer: ${label}` });

/// What an approval card shows of a tool call. A yes runs the stored input, so the card never shows less than
/// it changes; every line of an Edit is marked, so its text cannot pose as the other side or as a note.
export function approvalCode(tool: string, input: Record<string, unknown>): string {
  const { command, file_path: path, old_string: from, new_string: to, content, replace_all } = input;
  if (tool === "Bash" && typeof command === "string") {
    // The description only talks about the command; anything else changes how it runs.
    const rest = Object.entries(input).filter(([k]) => k !== "command" && k !== "description");
    return `$ ${command}` + (rest.length ? `\n${JSON.stringify(Object.fromEntries(rest))}` : "");
  }
  // The stored input runs whole: a key not shown below, or a line break in the path (which could
  // fake the -/+ lines), shows all of it instead.
  const known = tool === "Edit" ? ["file_path", "old_string", "new_string", "replace_all"] : tool === "Write" ? ["file_path", "content"] : null;
  if (!known || /[\r\n]/.test(String(path)) || Object.keys(input).some((k) => !known.includes(k))) return JSON.stringify(input);
  if (tool === "Edit" && typeof path === "string" && typeof from === "string" && typeof to === "string") {
    const mark = (sign: string, text: string) => text.split("\n").map((l) => `${sign} ${l}`);
    return [path, ...(replace_all ? ["(every occurrence)"] : []), ...mark("-", from), ...mark("+", to)].join("\n");
  }
  if (tool === "Write" && typeof path === "string" && typeof content === "string") return `${path}\n${content}`;
  return JSON.stringify(input);
}

type Call = typeof co;
/// `names`: agent id → name, for the sender of inbox items.
interface Sources { items: InboxItem[]; approvals: Approval[]; plans: Plan[]; mails: Mail[]; gates: GateRequest[]; proposals: Proposal[]; names: Map<string, string> }

/// The seven sources as one list of entries.
export function toEntries(s: Sources, call: Call): Entry[] {
  const reason = (r: string) => r || undefined;
  return [
    ...s.approvals.map((a): Entry => ({
      id: `approval:${a.id}`, kind: "approval", label: "Approval", from: a.agent, ms: a.created_ms, task: a.task_id,
      title: a.sudo ? `${a.agent} wants to run a command as ${a.sudo.run_as} on ${a.sudo.runner}` : `${a.agent} wants to use ${a.tool_name}`,
      // A sudo request is not a tool call of the CLI: its input carries the command that runs.
      code: a.sudo && typeof a.input.command === "string" ? `$ ${a.input.command}` : approvalCode(a.tool_name, a.input),
      ...(a.blocked_by && { body: `Blocked by auto mode: ${a.blocked_by}` }),
      ...(a.sudo && { body: a.sudo.reason, note: a.sudo.decidable ? "Files this command uses can change until it runs." : "Only a company admin can decide this." }),
      ...(a.sudo?.decidable !== false && {
        reason: true, yes: "Allow", no: "Deny",
        // Only admins can decide it, and the agent waits 4 minutes: shown whatever their department.
        ...(a.sudo && { personal: true }),
        decide: (allow: boolean, r: string) => call("POST", `/approvals/${a.id}/decide`, { allow, reason: reason(r) }),
      }),
    })),
    ...s.plans.map((p): Entry => ({
      id: `plan:${p.id}`, kind: "plan", label: "Plan", from: p.agent, ms: p.created_ms, task: p.task_id,
      title: `${p.agent} proposes a plan for ${p.task_title}`, body: p.summary, steps: p.steps,
      reason: true, yes: "Approve", no: "Reject",
      decide: (approve, r) => call("POST", `/plans/${p.id}/decide`, { approve, reason: reason(r) }),
    })),
    ...s.mails.map((m): Entry => ({
      id: `mail:${m.id}`, kind: "mail", label: "Mail draft", from: null, ms: m.created_ms, task: m.task_id,
      title: `To ${m.to.join(", ")}: ${m.subject}`, body: m.body, error: m.error, yes: "Send", no: "Discard",
      decide: (send) => call("POST", `/mails/${m.id}/decide`, { send }),
    })),
    ...s.gates.map((g): Entry => ({
      id: `gate:${g.id}`, kind: "gate", label: `Gate ${g.gate}`, from: null, ms: g.created_ms, task: g.task_id,
      title: g.action, body: g.detail || undefined,
      ...(g.decidable
        ? { yes: "Approve", no: "Deny", decide: (approve: boolean) => call("POST", `/gate-requests/${g.id}/decide`, { approve }) }
        : { note: "Decided at the gate itself." }),
    })),
    ...s.proposals.map((p): Entry => ({
      id: `proposal:${p.id}`, kind: "agent_change", label: p.new_agent ? "New agent" : "Agent change", from: p.from, ms: 0, task: null,
      title: p.new_agent ? `${p.from} proposes a new agent ${p.new_agent}` : `${p.from} proposes a change to ${p.target ?? "an agent"}`,
      body: p.reason, md: p.agent_md, yes: p.new_agent ? "Create" : "Apply", no: "Reject",
      ...(!!p.grants?.length && { warn: `${p.new_agent ? "Create" : "Apply"} also grants this agent the secrets: ${p.grants.join(", ")}` }),
      // The server grants only what was shown here.
      decide: (apply) => call("POST", `/proposals/${p.id}/decide`, { apply, grants: p.grants ?? [] }),
    })),
    ...s.items.map((i): Entry => {
      const base = {
        id: `item:${i.id}`, kind: i.kind, personal: !!i.user_id, from: (i.agent_id && s.names.get(i.agent_id)) || null, ms: i.updated_ms, task: i.task_id, title: i.message,
        label: i.kind.split(":")[0].replace(/_/g, " ") + (i.count > 1 ? ` ×${i.count}` : ""),
      };
      if (i.kind === "question") {
        const task = i.task_id;
        return {
          ...base, label: "Question", note: "Answer in the task thread.",
          ...(i.choices && task && { choices: i.choices, answer: (label: string) => answerWith(call, task, label) }),
        };
      }
      if (i.kind === "delivery_review" && i.task_id) {
        const task = i.task_id;
        return { ...base, label: "Delivery review", yes: "Let through", no: "Reject", decide: (approve) => call("POST", `/tasks/${task}/release`, { approve }) };
      }
      return { ...base, no: "Dismiss", decide: () => call("POST", `/inbox/${i.id}/dismiss`) };
    }),
  ];
}

/// For information only: nothing to do but dismissing (an auth failure needs its credential fixed).
export const fyi = (e: Entry) => !e.yes && !["question", "handover", "auth_failure"].includes(e.kind);

/// Tasks waiting in a department's inbox, as entries: opened and given an assignee in the task.
export const triageEntries = (tasks: Task[]): Entry[] =>
  tasks.filter((t) => t.triage && !["done", "cancelled"].includes(t.status)).map((t) => ({
    id: `triage:${t.id}`, kind: "handover", label: "Department inbox", from: null, ms: t.updated_ms, task: t.id, title: t.title,
    note: "Handed to the department: open the task (↵) and give it an assignee.",
  }));

const kindColor = (e: Entry) =>
  e.kind === "mail" ? "muted" : e.kind === "gate" || /^(run_|auth_)/.test(e.kind) ? "warn" : fyi(e) ? "muted" : "vio";

/// A decision waits 6 s for [u] Undo before it is sent.
const UNDO_MS = 6000;

/// Decisions inside their undo window: each runs when the window ends, or at once on `flush`.
/// `add` returns the undo, which says whether it still caught the decision.
export function undoWindow(ms: number) {
  const waiting = new Map<ReturnType<typeof setTimeout>, () => void>();
  return {
    add(run: () => void) {
      const t = setTimeout(() => {
        waiting.delete(t);
        run();
      }, ms);
      waiting.set(t, run);
      return () => {
        clearTimeout(t);
        return waiting.delete(t);
      };
    },
    flush() {
      waiting.forEach((run, t) => {
        clearTimeout(t);
        run();
      });
      waiting.clear();
    },
  };
}

/// The sources of decisions about a task.
type Decisions = Pick<Sources, "approvals" | "plans" | "mails" | "gates">;

/// What of `d` still waits for a person; with `task`, only what is about that task.
export function pending(d: Decisions, task?: string): Decisions {
  const on = (x: { task_id: string }) => task === undefined || x.task_id === task;
  return {
    approvals: d.approvals.filter((a) => a.status === "pending" && on(a)),
    plans: d.plans.filter((p) => p.status === "pending" && on(p)),
    mails: d.mails.filter((m) => m.status === "draft" && on(m)),
    gates: d.gates.filter((g) => g.state === "pending" && on(g)),
  };
}

const loadDecisions = async (call: Call): Promise<Decisions> => {
  const [approvals, plans, mails, gates] = await Promise.all([
    call("GET", "/approvals") as Promise<Approval[]>,
    call("GET", "/plans") as Promise<Plan[]>,
    call("GET", "/mails") as Promise<Mail[]>,
    call("GET", "/gate-requests") as Promise<GateRequest[]>,
  ]);
  return { approvals, plans, mails, gates };
};

/// The approvals, plans, mail drafts and gate requests of one task still waiting for a person: the task thread shows them.
export async function loadTaskDecisions(task: string, call: Call = co): Promise<Entry[]> {
  return toEntries({ ...pending(await loadDecisions(call), task), items: [], proposals: [], names: new Map() }, call);
}

/// Loads every source of the inbox (the dashboard reads the same), plus the visible tasks.
export async function loadInbox(call: Call = co) {
  const [items, decisions, proposals, me, tasks, agents] = await Promise.all([
    call("GET", "/inbox") as Promise<InboxItem[]>,
    loadDecisions(call),
    call("GET", "/proposals") as Promise<Proposal[]>,
    call("GET", "/me") as Promise<{ user_id: string }>,
    call("GET", "/tasks") as Promise<Task[]>,
    (call("GET", "/agents") as Promise<Agent[]>).catch(() => [] as Agent[]),
  ]);
  const entries = toEntries({
    // A handover notice is the same card as the task in its department's inbox (`triageEntries`).
    items: items.filter((i) => !["approval", "sudo", "agent_change", "plan", "mail", "gate", "handover"].includes(i.kind)),
    ...pending(decisions),
    proposals: proposals.filter((p) => p.status === "pending"),
    names: new Map(agents.map((a) => [a.id, a.name])),
  }, (method, path, body) => call(method, path, body, true)).concat(triageEntries(tasks));
  const mine = tasks.filter((t) => t.assignee_user_id === me.user_id && !t.held && !["done", "cancelled"].includes(t.status));
  return { entries, mine, tasks: new Map(tasks.map((t) => [t.id, t])) };
}

/// The entries a person sees: addressed to them, or in their departments (all of them with `all`).
export const forMe = (entries: Entry[], tasks: Map<string, Task>, own: string[], all: boolean) =>
  entries.filter((e) => e.personal || inMine(e.task ? tasks.get(e.task)?.department_id : null, own, all));

/// Everything waiting for a person: a list (needs you, for info) and the selected entry's detail with its decision.
export function Inbox() {
  const toast = useToast();
  const phone = usePhone();
  const { data, error, reload } = usePoll(() => loadInbox(), 10_000, []);
  const reloadRef = useRef(reload);
  reloadRef.current = reload;
  // Entries with a decision on its way (inside the undo window or being sent) stay out of the list.
  const [pending, setPending] = useState<Set<string>>(new Set());
  const hide = (ids: string[], on: boolean) => setPending((s) => {
    const n = new Set(s);
    ids.forEach((id) => (on ? n.add(id) : n.delete(id)));
    return n;
  });
  const { own } = useShell();
  const [all, setAll] = useState(false);
  const shown = data ? forMe(data.entries, data.tasks, own, all).filter((e) => !pending.has(e.id)) : [];
  const need = shown.filter((e) => !fyi(e));
  const info = shown.filter(fyi);
  const ordered = [...need, ...info];
  // The selection follows the entry; when it is gone, the one now at its place is selected.
  const [sel, setSel] = useState<{ id: string | null; i: number }>({ id: null, i: 0 });
  const at = Math.max(0, ordered.findIndex((e) => e.id === sel.id));
  const index = sel.id && ordered.some((e) => e.id === sel.id) ? at : Math.min(sel.i, ordered.length - 1);
  const cur = ordered[index] ?? null;
  const [reason, setReason] = useDraft(`inbox-reason:${cur?.id ?? ""}`);
  // Phone: list and detail are two views.
  const [open, setOpen] = useState(false);
  const focusItem = useRef(false);
  useEffect(() => {
    if (!focusItem.current) return;
    focusItem.current = false;
    if (cur) document.querySelector<HTMLElement>(`[data-entry="${CSS.escape(cur.id)}"]`)?.focus();
  });
  const pick = (i: number, focus: boolean) => {
    const e = ordered[i];
    if (!e) return;
    setSel({ id: e.id, i });
    focusItem.current = focus;
  };

  // Leaving the inbox or the page sends the waiting decisions at once instead of dropping them.
  const [queue] = useState(() => undoWindow(UNDO_MS));
  useEffect(() => {
    addEventListener("pagehide", queue.flush);
    return () => {
      removeEventListener("pagehide", queue.flush);
      queue.flush();
    };
  }, [queue]);

  /// Takes the entries off the list at once; `act` goes out when the undo window has passed.
  const send = (list: Entry[], act: (e: Entry) => Promise<unknown>, text: string) => {
    const ids = list.map((e) => e.id);
    hide(ids, true);
    setOpen(false);
    focusItem.current = !!document.activeElement?.closest("[data-pane='list'], [data-pane='detail']");
    const undo = queue.add(async () => {
      const failed: string[] = [];
      // All at once: on pagehide only the requests started right away still go out.
      await Promise.all(list.map((e) => act(e).catch((err) => failed.push(`${e.title}: ${err.message ?? err}`))));
      await reloadRef.current();
      hide(ids, false);
      if (failed.length) toast(`Not sent: ${failed.join("; ")}`);
    });
    toast(text, () => {
      if (undo()) hide(ids, false);
      else toast("Already sent.");
    });
  };
  const decide = (e: Entry, yes: boolean) => {
    const verb = yes ? e.yes : e.no;
    if (!verb || !e.decide) {
      if (e.kind === "question") return toast("Answer in the task thread: press enter to open it.");
      return toast(e.note ?? `Nothing to ${yes ? "approve" : "reject"} here.${e.no ? ` [x] ${e.no}.` : ""}`);
    }
    const r = e.reason ? reason.trim() : "";
    setReason("");
    send([e], (x) => x.decide!(yes, r), `${verb}: ${e.title}${r ? ` · reason: ${r}` : ""}`);
  };
  const dismissAll = () => {
    const list = info.filter((e) => e.decide);
    if (list.length) send(list, (e) => e.decide!(false, ""), `Dismissed ${list.length} notices.`);
  };
  const inList = () => {
    const p = document.activeElement?.closest<HTMLElement>("[data-pane]")?.dataset.pane;
    if (p && p !== "list" && p !== "detail") {
      toast("a, x and enter work in the inbox list. Press [ or ] to get there.");
      return false;
    }
    return true;
  };
  useHotkeys([
    { key: "j/k", text: "move", status: true, run: (k) => pick(Math.max(0, Math.min(ordered.length - 1, index + (k === "j" ? 1 : -1))), !!document.activeElement?.closest("[data-entry]")) },
    { key: "a", text: "yes", status: true, run: () => cur && inList() && decide(cur, true) },
    { key: "x", text: "no", status: true, run: () => cur && inList() && decide(cur, false) },
    { key: "enter", text: "open task", status: true, run: () => {
      if (!cur || !inList()) return;
      if (cur.task) location.hash = href({ view: "task", id: cur.task });
      else toast("No task is linked to this item.");
    } },
  ]);

  const item = (e: Entry, i: number) => (
    <button key={e.id} type="button" className="item" data-entry={e.id} aria-current={e === cur}
      onClick={() => { pick(i, false); if (phone) setOpen(true); }}>
      {e.from ? <Avatar name={e.from} agent size={21} /> : <span className="av-none" aria-hidden="true" />}
      <span className="fill">
        <span className={kindColor(e)}>{e.label}</span>{e.from && <> · {e.from}</>}<br />{e.title}
      </span>
      <span className="muted">{e.ms ? when(e.ms) : ""}</span>
    </button>
  );
  const listPane = (
    <Pane name="list" title={`inbox ${shown.length}`} className="flush">
      <ErrorLine error={error} />
      {own.length > 0 && (
        <div className="tools">
          <label className="inline"><input type="checkbox" checked={all} onChange={(e) => setAll(e.target.checked)} /> All departments</label>
        </div>
      )}
      {data && !shown.length ? <Empty title="Nothing is waiting." /> : (
        <div className="list">
          {need.length > 0 && <div className="ibx-grp"><h3>needs you {need.length}</h3></div>}
          {need.map((e, i) => item(e, i))}
          {info.length > 0 && (
            <div className="ibx-grp">
              <h3>for info {info.length}</h3>
              {info.some((e) => e.decide) && <Button size="sm" onClick={dismissAll}>Dismiss all</Button>}
            </div>
          )}
          {info.map((e, i) => item(e, need.length + i))}
        </div>
      )}
    </Pane>
  );
  const minePane = data && data.mine.length > 0 && (
    <Pane name="mine" title={`my tasks ${data.mine.length}`} className="flush">
      <div className="list">
        {data.mine.map((t) => (
          <a key={t.id} className="item" href={href({ view: "task", id: t.id })}>
            <span className="fill">{t.title}<br /><span className="muted">{t.status.replace(/_/g, " ")} · {t.due_ms ? `due ${when(t.due_ms)}` : "no due date"}</span></span>
          </a>
        ))}
      </div>
    </Pane>
  );
  const detailPane = cur ? (
    <Pane name="detail" title={`${cur.label}${cur.from ? ` · ${cur.from}` : ""}`} className="grow ibx-detail">
      <Detail key={cur.id} e={cur} task={cur.task ? data?.tasks.get(cur.task) : undefined}
        reason={reason} setReason={setReason} decide={(yes) => decide(cur, yes)}
        answer={(label) => send([cur], (e) => e.answer!(label), `Answer: ${label} · ${cur.title}`)} back={phone ? () => setOpen(false) : undefined} />
    </Pane>
  ) : !phone && data ? (
    <Pane name="detail" title="detail" className="grow ibx-detail"><Empty title="Nothing is waiting." hint="Questions, approvals and failing runs show up here." /></Pane>
  ) : null;
  return (
    <>
      <h1 className="sr">Inbox</h1>
      {phone && open && cur ? detailPane : (
        <>
          <div className="col side ibx-side">{listPane}{minePane}</div>
          {!phone && detailPane}
        </>
      )}
    </>
  );
}

function Detail(
  { e, task, reason, setReason, decide, answer, back }:
  { e: Entry; task?: Task; reason: string; setReason: (v: string) => void; decide: (yes: boolean) => void; answer: (label: string) => void; back?: () => void },
) {
  const taskUrl = e.task ? href({ view: "task", id: e.task }) : null;
  const head = useRef<HTMLHeadingElement>(null);
  // Phone: the detail replaces the list, so its heading takes the focus.
  useEffect(() => {
    if (back) head.current?.focus();
  }, [back]);
  return (
    <div className="stack ibx-body">
      {back && <div><Button onClick={back}>← inbox</Button></div>}
      <div className="row">
        {e.from && <Avatar name={e.from} agent size={48} />}
        <div className="stack gap2">
          <h3 ref={head} tabIndex={-1}>{e.title}</h3>
          {e.ms > 0 && <p className="muted">{when(e.ms)}</p>}
        </div>
      </div>
      {taskUrl && (
        <a className="ibx-task" href={taskUrl}>
          <span className="fill">{task?.title ?? "Task"}{task && <><br /><span className="muted">{task.status.replace(/_/g, " ")}{task.due_ms ? ` · due ${when(task.due_ms)}` : ""}</span></>}</span>
          <span className="vio" aria-hidden="true">→</span>
        </a>
      )}
      <EntryBody e={e} />
      {e.choices && <Options choices={e.choices} pick={answer} />}
      <form className="stack" onSubmit={(ev) => { ev.preventDefault(); decide(true); }}>
        {e.reason && e.yes && (
          <label>Reason (optional)
            <input value={reason} onChange={(ev) => setReason(ev.target.value)} autoComplete="off" />
            <span className="hint"><Key k="enter" /> = {e.yes}</span>
          </label>
        )}
        <div className="row wrap">
          {e.yes && <Button variant="primary" type="submit">[a] {e.yes}</Button>}
          {e.no && <Button onClick={() => decide(false)}>[x] {e.no}</Button>}
          {e.kind === "question" && taskUrl && <a className={e.choices ? "btn" : "btn primary"} href={taskUrl}>{e.choices ? "Answer in your own words" : "Answer in the task thread"}</a>}
          {e.note && e.kind !== "question" && <p className="muted">{e.note}</p>}
        </div>
      </form>
    </div>
  );
}

/// What an entry says beyond its title: the inbox detail and the card in the task thread show the same.
function EntryBody({ e }: { e: Entry }) {
  return (
    <>
      {e.body && <p className="prose pre">{e.body}</p>}
      {e.code && <pre className="code">{e.code}</pre>}
      {e.steps && (
        <ol className="steps">
          {e.steps.map((s, i) => (
            <li key={i}>
              {s.title}
              {s.after.length > 0 && <span className="muted"> after {s.after.map((a) => a + 1).join(", ")}</span>}
              {s.description && <span className="hint pre">{s.description}</span>}
            </li>
          ))}
        </ol>
      )}
      {e.warn && <p className="warn">{e.warn}</p>}
      {e.error && <p className="alert" role="alert">Last attempt failed: {e.error}</p>}
      {e.md && <details className="more"><summary>Show AGENT.md</summary><pre className="code">{e.md}</pre></details>}
    </>
  );
}

/// A decision waiting on a task, decided right in its thread: the same card and verbs as in the inbox.
export function DecisionCard({ e, done }: { e: Entry; done: () => unknown }) {
  const act = useAction();
  const [reason, setReason] = useDraft(`inbox-reason:${e.id}`);
  const decide = (yes: boolean) =>
    act.run(() => e.decide!(yes, e.reason ? reason.trim() : ""), done).then((ok) => ok && setReason(""));
  return (
    <form className="stack gap6 tk-decision" aria-label={`${e.label}: ${e.title}`} onSubmit={(ev) => { ev.preventDefault(); decide(true); }}>
      <p><span className={kindColor(e)}>{e.label}</span>{e.ms > 0 && <span className="muted"> · {when(e.ms)}</span>}<br /><strong>{e.title}</strong></p>
      <EntryBody e={e} />
      {e.decide && e.reason && e.yes && (
        <label>Reason (optional)
          <input value={reason} onChange={(ev) => setReason(ev.target.value)} autoComplete="off" />
        </label>
      )}
      <div className="row wrap">
        {e.decide && e.yes && <Button variant="primary" size="sm" type="submit" disabled={act.busy}>{e.yes}</Button>}
        {e.decide && e.no && <Button size="sm" disabled={act.busy} onClick={() => decide(false)}>{e.no}</Button>}
        {e.note && <span className="muted">{e.note}</span>}
      </div>
      <ErrorLine error={act.error} />
    </form>
  );
}

/// A question's options as buttons; the recommended one is the primary button.
export function Options({ choices, pick, disabled }: { choices: Choices; pick: (label: string) => void; disabled?: boolean }) {
  return (
    <ul className="choices" aria-label="Options">
      {choices.options.map((o, i) => (
        <li key={o.label}>
          <Button variant={i === choices.recommended ? "primary" : "secondary"} disabled={disabled} onClick={() => pick(o.label)}>{o.label}</Button>
          {(i === choices.recommended || o.consequence) && (
            <span className="fill">
              {i === choices.recommended && <span className="vio">recommended{o.consequence ? " · " : ""}</span>}{o.consequence}
            </span>
          )}
        </li>
      ))}
    </ul>
  );
}

/// Lets an agent's task through to the person it is for, or rejects it.
export function Release({ task, done }: { task: string; done: () => void }) {
  const act = useAction();
  const release = (approve: boolean) => act.run(() => co("POST", `/tasks/${task}/release`, { approve }), done);
  return (
    <>
      <Button variant="primary" size="sm" onClick={() => release(true)} disabled={act.busy}>Let through</Button>
      <Button variant="danger" size="sm" onClick={() => release(false)} disabled={act.busy}>Reject</Button>
      <ErrorLine error={act.error} />
    </>
  );
}
