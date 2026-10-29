import { useEffect, useState } from "react";
import { co, type Project } from "../api";
import { usePoll } from "../poll";
import { Button, ErrorLine, Page, PageHeader, Row, Rows, Section, useAction } from "./common";

interface Usage { key: string | null; name: string | null; tokens: number; cost_usd: number; runs: number }
interface Budget { scope: string; id: string; name?: string; monthly_tokens: number; used: number }
interface Report { month: string; total: Usage | null; agents: Usage[]; projects: Usage[]; models: Usage[]; budgets: Budget[] }

const fmt = (n: number) => n.toLocaleString();
const usd = (n: number) => `$${n.toFixed(2)}`;

function thisMonth(): string {
  const d = new Date();
  return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
}

/// Usage is always visible (anti-goal 3): tokens and the CLI's API-equivalent cost estimate.
export function Costs({ slug }: { slug: string }) {
  const [month, setMonth] = useState(thisMonth);
  const { data, error, reload } = usePoll(() => co(slug)("GET", `/usage?month=${month}`) as Promise<Report>, 30_000, [slug, month]);
  const [budgeting, setBudgeting] = useState(false);
  const act = useAction();
  const table = (title: string, rows: Usage[]) => (
    <Section title={title}>
      {rows.length === 0 ? <p className="hint">No runs.</p> : (
        <div className="table-wrap">
          <table className="table">
            <thead><tr><th scope="col">Name</th><th scope="col">Tokens</th><th scope="col">Cost (API equivalent)</th><th scope="col">Runs</th></tr></thead>
            <tbody>
              {rows.map((r, i) => (
                <tr key={i}><td>{r.name ?? r.key ?? "no project"}</td><td>{fmt(r.tokens)}</td><td>{usd(r.cost_usd)}</td><td>{r.runs}</td></tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Section>
  );
  return (
    <Page kind="list">
      <PageHeader title="Costs"
        actions={<label className="inline">Month <input type="month" value={month} onChange={(e) => e.target.value && setMonth(e.target.value)} /></label>} />
      <ErrorLine error={error} />
      {data && (
        <>
          <div className="stack">
            <p className="stat">
              {fmt(data.total?.tokens ?? 0)} tokens · {usd(data.total?.cost_usd ?? 0)} · {data.total?.runs ?? 0} runs
            </p>
            <p className="hint">Tokens count input, output and cache writes of every model, subagents included. Cost is the CLI's API-equivalent estimate, not a bill.</p>
          </div>
          <Section title="Budgets" actions={!budgeting && <Button size="sm" onClick={() => setBudgeting(true)}>Set a budget</Button>}>
            {budgeting && <BudgetForm slug={slug} close={() => setBudgeting(false)} done={reload} />}
            {data.budgets.length === 0 && <p className="hint">No budgets set.</p>}
            {data.budgets.length > 0 && (
              <Rows>
                {data.budgets.map((b) => {
                  const pct = Math.min(100, Math.round((b.used / b.monthly_tokens) * 100));
                  return (
                    <Row key={`${b.scope}/${b.id}`} title={b.scope === "company" ? "Company" : `${b.scope} ${b.name ?? b.id.slice(-6)}`}
                      meta={`${fmt(b.used)} / ${fmt(b.monthly_tokens)} (${pct} %)`}
                      trailing={b.scope !== "agent" && (
                        <Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => co(slug)("DELETE", `/budgets/${b.scope}/${b.id}`), reload)}>Remove</Button>
                      )}>
                      <div className="bar" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct}>
                        <div className={pct >= 100 ? "full" : pct >= 80 ? "warn" : ""} style={{ width: `${pct}%` }} />
                      </div>
                    </Row>
                  );
                })}
              </Rows>
            )}
            <ErrorLine error={act.error} />
          </Section>
          {table("By agent", data.agents)}
          {table("By project", data.projects)}
          {table("By model", data.models)}
        </>
      )}
    </Page>
  );
}

/// Monthly token limits for the company or a project (spec §13); agents' limits live in their AGENT.md.
function BudgetForm({ slug, close, done }: { slug: string; close: () => void; done: () => void }) {
  const [projects, setProjects] = useState<Project[]>([]);
  const [scope, setScope] = useState("company/company");
  const [tokens, setTokens] = useState("");
  const act = useAction();
  // Projects load only once the form opens.
  useEffect(() => {
    (co(slug)("GET", "/projects") as Promise<Project[]>).then(setProjects).catch(() => {});
  }, [slug]);
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(() => co(slug)("PUT", `/budgets/${scope}`, { monthly_tokens: Number(tokens) }), () => { close(); done(); });
  };
  return (
    <form className="row wrap" onSubmit={submit}>
      <select aria-label="Budget for" value={scope} onChange={(e) => setScope(e.target.value)}>
        <option value="company/company">the company</option>
        {projects.map((p) => <option key={p.id} value={`project/${p.id}`}>project {p.name}</option>)}
      </select>
      <label className="inline">tokens a month
        <input inputMode="numeric" pattern="[0-9]+" value={tokens} onChange={(e) => setTokens(e.target.value)} required size={12} />
      </label>
      <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
      <Button onClick={close}>Cancel</Button>
      <ErrorLine error={act.error} />
    </form>
  );
}
