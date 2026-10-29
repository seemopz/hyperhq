import { useState, type ReactNode } from "react";
import { co, type InboxItem, type Task } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { Button, Empty, ErrorLine, openOnClick, Page, PageHeader, Row, Rows, Section, useAction, when } from "./common";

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
  const decisions = data && (
    <div className="stack">
      {data.approvals.map((a) => <ApprovalCard key={a.id} slug={slug} a={a} done={reload} />)}
      {data.plans.map((p) => <PlanCard key={p.id} slug={slug} p={p} done={reload} />)}
      {data.mails.map((m) => <MailCard key={m.id} slug={slug} m={m} done={reload} />)}
      {data.gates.map((g) => <GateCard key={g.id} slug={slug} g={g} done={reload} />)}
      {data.proposals.map((p) => <ProposalCard key={p.id} slug={slug} p={p} done={reload} />)}
      {data.items.map((i) => <NoticeCard key={i.id} slug={slug} i={i} done={reload} />)}
    </div>
  );
  return (
    <Page kind="list">
      <PageHeader title="Inbox" meta={data && !empty ? "Questions, decisions and failing runs that wait for you" : undefined} />
      <ErrorLine error={error} />
      {empty && <Empty title="Nothing is waiting." hint="Questions, approvals and failing runs show up here." />}
      {data && data.mine.length > 0 ? (
        <>
          <Section title="My tasks">
            <Rows>
              {data.mine.map((t) => (
                <Row key={t.id} href={href({ view: "task", slug, id: t.id })} title={t.title}
                  meta={<>{t.status.replace(/_/g, " ")}{t.due_ms ? ` · due ${when(t.due_ms)}` : ""}</>} />
              ))}
            </Rows>
          </Section>
          <Section title="Notices">{decisions}</Section>
        </>
      ) : decisions}
    </Page>
  );
}

/// One inbox item: kind and time on top, what it is about, then the decision.
function Item(
  { kind, label, ms, title, slug, task, actions, error, children }:
  { kind: string; label: string; ms: number; title: ReactNode; slug: string; task?: string | null; actions?: ReactNode; error?: string | null; children?: ReactNode },
) {
  const url = task ? href({ view: "task", slug, id: task }) : null;
  return (
    <article className={`card inbox k-${kind}${url ? " linked" : ""}`} onClick={openOnClick(url)}>
      <div className="row">
        <span className="kind">{label}</span>
        <span className="spacer" />
        <span className="meta">{when(ms)}</span>
      </div>
      <p className="message">{title}</p>
      {children}
      <div className="actions">
        {actions}
        <span className="spacer" />
        {url && <a href={url}>Open task →</a>}
      </div>
      <ErrorLine error={error ?? null} />
    </article>
  );
}

function NoticeCard({ slug, i, done }: { slug: string; i: InboxItem; done: () => void }) {
  return (
    <Item slug={slug} kind={i.kind} label={i.kind.split(":")[0].replace(/_/g, " ") + (i.count > 1 ? ` ×${i.count}` : "")} ms={i.updated_ms} title={i.message} task={i.task_id}
      actions={<>
        {i.kind === "delivery_review" && i.task_id && <Release slug={slug} task={i.task_id} done={done} />}
        {!["question", "delivery_review"].includes(i.kind) && <Dismiss slug={slug} id={i.id} done={done} />}
      </>} />
  );
}

function ApprovalCard({ slug, a, done }: { slug: string; a: Approval; done: () => void }) {
  const [reason, setReason] = useState("");
  const act = useAction();
  const decide = (allow: boolean) =>
    act.run(() => co(slug)("POST", `/approvals/${a.id}/decide`, { allow, reason: reason || undefined }), done);
  const command = typeof a.input.command === "string" ? a.input.command : JSON.stringify(a.input);
  return (
    <Item slug={slug} kind="approval" label="Approval" ms={a.created_ms} title={`${a.agent} wants to use ${a.tool_name}`} task={a.task_id} error={act.error}
      actions={<>
        <input aria-label="Reason (optional)" placeholder="Reason (optional)" value={reason} onChange={(e) => setReason(e.target.value)} />
        <Button variant="primary" size="sm" onClick={() => decide(true)} disabled={act.busy}>Allow</Button>
        <Button variant="danger" size="sm" onClick={() => decide(false)} disabled={act.busy}>Deny</Button>
      </>}>
      <pre className="cmd">{command}</pre>
    </Item>
  );
}

function Dismiss({ slug, id, done }: { slug: string; id: string; done: () => void }) {
  const act = useAction();
  return (
    <>
      <Button variant="ghost" size="sm" disabled={act.busy} onClick={() => act.run(() => co(slug)("POST", `/inbox/${id}/dismiss`), done)}>Dismiss</Button>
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
      <Button variant="primary" size="sm" onClick={() => release(true)} disabled={act.busy}>Let through</Button>
      <Button variant="danger" size="sm" onClick={() => release(false)} disabled={act.busy}>Reject</Button>
      <ErrorLine error={act.error} />
    </>
  );
}

function GateCard({ slug, g, done }: { slug: string; g: GateRequest; done: () => void }) {
  const act = useAction();
  const decide = (approve: boolean) => act.run(() => co(slug)("POST", `/gate-requests/${g.id}/decide`, { approve }), done);
  return (
    <Item slug={slug} kind="gate" label={`Gate ${g.gate}`} ms={g.created_ms} title={g.action} task={g.task_id} error={act.error}
      actions={g.decidable ? (
        <>
          <Button variant="primary" size="sm" onClick={() => decide(true)} disabled={act.busy}>Approve</Button>
          <Button variant="danger" size="sm" onClick={() => decide(false)} disabled={act.busy}>Deny</Button>
        </>
      ) : <span className="hint">Decided at the gate itself.</span>}>
      {g.detail && <p className="pre">{g.detail}</p>}
    </Item>
  );
}

function MailCard({ slug, m, done }: { slug: string; m: Mail; done: () => void }) {
  const act = useAction();
  const decide = (send: boolean) => act.run(() => co(slug)("POST", `/mails/${m.id}/decide`, { send }), done);
  return (
    <Item slug={slug} kind="mail" label="Mail draft" ms={m.created_ms} title={`To ${m.to.join(", ")}: ${m.subject}`} task={m.task_id} error={act.error}
      actions={<>
        <Button variant="primary" size="sm" onClick={() => decide(true)} disabled={act.busy}>Send</Button>
        <Button variant="danger" size="sm" onClick={() => decide(false)} disabled={act.busy}>Discard</Button>
      </>}>
      <pre className="doc">{m.body}</pre>
      {m.error && <p className="error">Last attempt failed: {m.error}</p>}
    </Item>
  );
}

function PlanCard({ slug, p, done }: { slug: string; p: Plan; done: () => void }) {
  const [reason, setReason] = useState("");
  const act = useAction();
  const decide = (approve: boolean) =>
    act.run(() => co(slug)("POST", `/plans/${p.id}/decide`, { approve, reason: reason || undefined }), done);
  return (
    <Item slug={slug} kind="plan" label="Plan" ms={p.created_ms} title={`${p.agent} proposes a plan for ${p.task_title}`} task={p.task_id} error={act.error}
      actions={<>
        <input aria-label="Reason (optional)" placeholder="Reason (optional)" value={reason} onChange={(e) => setReason(e.target.value)} />
        <Button variant="primary" size="sm" onClick={() => decide(true)} disabled={act.busy}>Approve</Button>
        <Button variant="danger" size="sm" onClick={() => decide(false)} disabled={act.busy}>Reject</Button>
      </>}>
      <p className="pre">{p.summary}</p>
      <ol className="steps">
        {p.steps.map((s, i) => (
          <li key={i}>
            {s.title}
            {s.after.length > 0 && <span className="hint">after {s.after.map((a) => a + 1).join(", ")}</span>}
            {s.description && <span className="hint pre">{s.description}</span>}
          </li>
        ))}
      </ol>
    </Item>
  );
}

function ProposalCard({ slug, p, done }: { slug: string; p: Proposal; done: () => void }) {
  const act = useAction();
  const [open, setOpen] = useState(false);
  const decide = (apply: boolean) => act.run(() => co(slug)("POST", `/proposals/${p.id}/decide`, { apply }), done);
  return (
    <Item slug={slug} kind="agent_change" label="Agent change" ms={0} title={`${p.from} proposes a change to ${p.target ?? "an agent"}`} error={act.error}
      actions={<>
        <Button variant="primary" size="sm" onClick={() => decide(true)} disabled={act.busy}>Apply</Button>
        <Button variant="danger" size="sm" onClick={() => decide(false)} disabled={act.busy}>Reject</Button>
        <Button variant="ghost" size="sm" onClick={() => setOpen(!open)} aria-expanded={open}>{open ? "Hide" : "Show"} AGENT.md</Button>
      </>}>
      <p>{p.reason}</p>
      {open && <pre className="doc">{p.agent_md}</pre>}
    </Item>
  );
}
