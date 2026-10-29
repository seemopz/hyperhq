import { useState } from "react";
import { co, type InboxItem, type Task } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { ErrorLine, useAction, when } from "./common";

interface Approval {
  id: string;
  task_id: string;
  agent: string;
  tool_name: string;
  input: Record<string, unknown>;
  status: string;
  created_ms: number;
}

interface PlanStep {
  title: string;
  description: string;
  assignee_agent_id: string | null;
  assignee_user_id: string | null;
  after: number[];
}

interface Plan {
  id: string;
  task_id: string;
  task_title: string;
  agent: string;
  summary: string;
  steps: PlanStep[];
  status: string;
  created_ms: number;
}

interface GateRequest {
  id: string;
  gate: string;
  task_id: string;
  action: string;
  detail: string;
  state: string;
  decidable: boolean;
  created_ms: number;
}

interface Mail {
  id: string;
  task_id: string;
  to: string[];
  subject: string;
  body: string;
  status: string;
  error: string | null;
  created_ms: number;
}

interface Proposal {
  id: string;
  from: string;
  target: string | null;
  agent_md: string;
  reason: string;
  status: string;
}

/// Everything waiting for a person: questions, approvals, failing runs, agent proposals.
export function Inbox({ slug }: { slug: string }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(
    async () => {
      const [items, approvals, proposals, plans, mails, gateRequests, me, tasks] = await Promise.all([
        call("GET", "/inbox") as Promise<InboxItem[]>,
        call("GET", "/approvals") as Promise<Approval[]>,
        call("GET", "/proposals") as Promise<Proposal[]>,
        call("GET", "/plans") as Promise<Plan[]>,
        call("GET", "/mails") as Promise<Mail[]>,
        call("GET", "/gate-requests") as Promise<GateRequest[]>,
        call("GET", "/me") as Promise<{ user_id: string }>,
        call("GET", "/tasks") as Promise<Task[]>,
      ]);
      return {
        mine: tasks.filter((t) => t.assignee_user_id === me.user_id && !t.held && !["done", "cancelled"].includes(t.status)),
        items: items.filter((i) => !["approval", "agent_change", "plan", "mail", "gate"].includes(i.kind)),
        gates: gateRequests.filter((g) => g.state === "pending"),
        mails: mails.filter((m) => m.status === "draft"),
        approvals: approvals.filter((a) => a.status === "pending"),
        plans: plans.filter((p) => p.status === "pending"),
        proposals: proposals.filter((p) => p.status === "pending"),
      };
    },
    10_000,
    [slug],
  );
  const empty = data && data.mine.length + data.items.length + data.approvals.length + data.proposals.length + data.plans.length + data.mails.length + data.gates.length === 0;
  return (
    <section>
      <h2>Waiting for you</h2>
      <ErrorLine error={error} />
      {empty && (
        <div className="empty">
          <span className="empty-mark" aria-hidden="true">✓</span>
          <p>Nothing is waiting.</p>
          <p className="muted small">Questions, approvals and failing runs show up here.</p>
        </div>
      )}
      {data && data.mine.length > 0 && (
        <>
          <h3>My tasks</h3>
          <ul className="list">
            {data.mine.map((t) => (
              <li key={t.id}>
                <a href={href({ view: "task", slug, id: t.id })}>{t.title}</a>{" "}
                <span className="muted small">{t.status.replace(/_/g, " ")}{t.due_ms ? ` · due ${when(t.due_ms)}` : ""}</span>
              </li>
            ))}
          </ul>
          <h3>Notices</h3>
        </>
      )}
      {data?.approvals.map((a) => <ApprovalCard key={a.id} slug={slug} a={a} done={reload} />)}
      {data?.plans.map((p) => <PlanCard key={p.id} slug={slug} p={p} done={reload} />)}
      {data?.mails.map((m) => <MailCard key={m.id} slug={slug} m={m} done={reload} />)}
      {data?.gates.map((g) => <GateCard key={g.id} slug={slug} g={g} done={reload} />)}
      {data?.proposals.map((p) => <ProposalCard key={p.id} slug={slug} p={p} done={reload} />)}
      {data?.items.map((i) => (
        <article key={i.id} className={`card inbox k-${i.kind}`}>
          <div className="row">
            <span className="kind">{i.kind.split(":")[0].replace(/_/g, " ")}</span>
            {i.count > 1 && <span className="badge">×{i.count}</span>}
            <span className="spacer" />
            <span className="muted small">{when(i.updated_ms)}</span>
          </div>
          <p className="message">{i.message}</p>
          <div className="row wrap">
            {i.kind === "delivery_review" && i.task_id && <Release slug={slug} task={i.task_id} done={reload} />}
            {i.task_id && <a href={href({ view: "task", slug, id: i.task_id })}>Open task →</a>}
            {!["question", "delivery_review"].includes(i.kind) && <Dismiss slug={slug} id={i.id} done={reload} />}
          </div>
        </article>
      ))}
    </section>
  );
}

function ApprovalCard({ slug, a, done }: { slug: string; a: Approval; done: () => void }) {
  const [reason, setReason] = useState("");
  const act = useAction();
  const decide = (allow: boolean) =>
    act.run(() => co(slug)("POST", `/approvals/${a.id}/decide`, { allow, reason: reason || undefined }), done);
  const command = typeof a.input.command === "string" ? a.input.command : JSON.stringify(a.input);
  return (
    <article className="card inbox k-approval">
      <div className="row">
        <strong>{a.agent} wants to use {a.tool_name}</strong>
        <span className="spacer" />
        <span className="muted small">{when(a.created_ms)}</span>
      </div>
      <pre className="cmd">{command}</pre>
      <div className="row wrap">
        <input aria-label="Reason (optional)" placeholder="Reason (optional)" value={reason} onChange={(e) => setReason(e.target.value)} />
        <button onClick={() => decide(true)} disabled={act.busy}>Allow</button>
        <button className="danger" onClick={() => decide(false)} disabled={act.busy}>Deny</button>
        <a href={href({ view: "task", slug, id: a.task_id })}>Task →</a>
      </div>
      <ErrorLine error={act.error} />
    </article>
  );
}

function Dismiss({ slug, id, done }: { slug: string; id: string; done: () => void }) {
  const act = useAction();
  return (
    <>
      <button className="link" disabled={act.busy} onClick={() => act.run(() => co(slug)("POST", `/inbox/${id}/dismiss`), done)}>Dismiss</button>
      <ErrorLine error={act.error} />
    </>
  );
}

/// Lets an agent's task through to the person it is for, or rejects it.
export function Release({ slug, task, done }: { slug: string; task: string; done: () => void }) {
  const act = useAction();
  const release = (approve: boolean) => act.run(() => co(slug)("POST", `/tasks/${task}/release`, { approve }), done);
  return (
    <>
      <button onClick={() => release(true)} disabled={act.busy}>Let through</button>
      <button className="danger" onClick={() => release(false)} disabled={act.busy}>Reject</button>
      <ErrorLine error={act.error} />
    </>
  );
}

function GateCard({ slug, g, done }: { slug: string; g: GateRequest; done: () => void }) {
  const act = useAction();
  const decide = (approve: boolean) => act.run(() => co(slug)("POST", `/gate-requests/${g.id}/decide`, { approve }), done);
  return (
    <article className="card inbox k-gate">
      <div className="row">
        <strong>Gate {g.gate}: {g.action}</strong>
        <span className="spacer" />
        <span className="muted small">{when(g.created_ms)}</span>
      </div>
      {g.detail && <p className="pre">{g.detail}</p>}
      <div className="row wrap">
        {g.decidable ? (
          <>
            <button onClick={() => decide(true)} disabled={act.busy}>Approve</button>
            <button className="danger" onClick={() => decide(false)} disabled={act.busy}>Deny</button>
          </>
        ) : (
          <span className="muted small">Decided at the gate itself.</span>
        )}
        <a href={href({ view: "task", slug, id: g.task_id })}>Task →</a>
      </div>
      <ErrorLine error={act.error} />
    </article>
  );
}

function MailCard({ slug, m, done }: { slug: string; m: Mail; done: () => void }) {
  const act = useAction();
  const decide = (send: boolean) => act.run(() => co(slug)("POST", `/mails/${m.id}/decide`, { send }), done);
  return (
    <article className="card inbox k-mail">
      <div className="row">
        <strong>Mail to {m.to.join(", ")}</strong>
        <span className="spacer" />
        <span className="muted small">{when(m.created_ms)}</span>
      </div>
      <p><strong>{m.subject}</strong></p>
      <pre className="doc">{m.body}</pre>
      {m.error && <p className="error small">Last attempt failed: {m.error}</p>}
      <div className="row wrap">
        <button onClick={() => decide(true)} disabled={act.busy}>Send</button>
        <button className="danger" onClick={() => decide(false)} disabled={act.busy}>Discard</button>
        <a href={href({ view: "task", slug, id: m.task_id })}>Task →</a>
      </div>
      <ErrorLine error={act.error} />
    </article>
  );
}

function PlanCard({ slug, p, done }: { slug: string; p: Plan; done: () => void }) {
  const [reason, setReason] = useState("");
  const act = useAction();
  const decide = (approve: boolean) =>
    act.run(() => co(slug)("POST", `/plans/${p.id}/decide`, { approve, reason: reason || undefined }), done);
  return (
    <article className="card inbox k-plan">
      <div className="row">
        <strong>{p.agent} proposes a plan for {p.task_title}</strong>
        <span className="spacer" />
        <span className="muted small">{when(p.created_ms)}</span>
      </div>
      <p className="pre">{p.summary}</p>
      <ol>
        {p.steps.map((s, i) => (
          <li key={i}>
            {s.title}
            {s.after.length > 0 && <span className="muted small"> · after {s.after.map((a) => a + 1).join(", ")}</span>}
            {s.description && <div className="muted small pre">{s.description}</div>}
          </li>
        ))}
      </ol>
      <div className="row wrap">
        <input aria-label="Reason (optional)" placeholder="Reason (optional)" value={reason} onChange={(e) => setReason(e.target.value)} />
        <button onClick={() => decide(true)} disabled={act.busy}>Approve</button>
        <button className="danger" onClick={() => decide(false)} disabled={act.busy}>Reject</button>
        <a href={href({ view: "task", slug, id: p.task_id })}>Task →</a>
      </div>
      <ErrorLine error={act.error} />
    </article>
  );
}

function ProposalCard({ slug, p, done }: { slug: string; p: Proposal; done: () => void }) {
  const act = useAction();
  const [open, setOpen] = useState(false);
  const decide = (apply: boolean) => act.run(() => co(slug)("POST", `/proposals/${p.id}/decide`, { apply }), done);
  return (
    <article className="card inbox k-agent_change">
      <strong>{p.from} proposes a change to {p.target ?? "an agent"}</strong>
      <p>{p.reason}</p>
      <button className="link" onClick={() => setOpen(!open)} aria-expanded={open}>{open ? "Hide" : "Show"} AGENT.md</button>
      {open && <pre className="doc">{p.agent_md}</pre>}
      <div className="row">
        <button onClick={() => decide(true)} disabled={act.busy}>Apply</button>
        <button className="danger" onClick={() => decide(false)} disabled={act.busy}>Reject</button>
      </div>
      <ErrorLine error={act.error} />
    </article>
  );
}
