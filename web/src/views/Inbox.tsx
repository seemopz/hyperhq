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
      const [items, approvals, proposals, me, tasks] = await Promise.all([
        call("GET", "/inbox") as Promise<InboxItem[]>,
        call("GET", "/approvals") as Promise<Approval[]>,
        call("GET", "/proposals") as Promise<Proposal[]>,
        call("GET", "/me") as Promise<{ user_id: string }>,
        call("GET", "/tasks") as Promise<Task[]>,
      ]);
      return {
        mine: tasks.filter((t) => t.assignee_user_id === me.user_id && !t.held && !["done", "cancelled"].includes(t.status)),
        items: items.filter((i) => i.kind !== "approval" && i.kind !== "agent_change"),
        approvals: approvals.filter((a) => a.status === "pending"),
        proposals: proposals.filter((p) => p.status === "pending"),
      };
    },
    10_000,
    [slug],
  );
  const empty = data && data.items.length + data.approvals.length + data.proposals.length === 0;
  return (
    <section>
      <h2>Waiting for you</h2>
      <ErrorLine error={error} />
      {empty && <p className="muted">Nothing is waiting. Good.</p>}
      {data && data.mine.length > 0 && (
        <>
          <h3>My tasks</h3>
          <ul>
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
      {data?.proposals.map((p) => <ProposalCard key={p.id} slug={slug} p={p} done={reload} />)}
      {data?.items.map((i) => (
        <article key={i.id} className={`card inbox k-${i.kind}`}>
          <div className="row">
            <strong>{i.kind.replace(/_/g, " ")}</strong>
            {i.count > 1 && <span className="badge">×{i.count}</span>}
            <span className="spacer" />
            <span className="muted small">{when(i.updated_ms)}</span>
          </div>
          <p>{i.message}</p>
          {i.task_id && <a href={href({ view: "task", slug, id: i.task_id })}>Open task →</a>}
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
