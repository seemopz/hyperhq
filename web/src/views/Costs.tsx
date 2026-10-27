import { useState } from "react";
import { co } from "../api";
import { usePoll } from "../poll";
import { ErrorLine } from "./common";

interface Row { key: string | null; name: string | null; tokens: number; cost_usd: number; runs: number }
interface Budget { scope: string; id: string; name?: string; monthly_tokens: number; used: number }
interface Report { month: string; total: Row | null; agents: Row[]; projects: Row[]; models: Row[]; budgets: Budget[] }

const fmt = (n: number) => n.toLocaleString();
const usd = (n: number) => `$${n.toFixed(2)}`;

function thisMonth(): string {
  const d = new Date();
  return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
}

/// Usage is always visible (anti-goal 3): tokens and the CLI's API-equivalent cost estimate.
export function Costs({ slug }: { slug: string }) {
  const [month, setMonth] = useState(thisMonth);
  const { data, error } = usePoll(() => co(slug)("GET", `/usage?month=${month}`) as Promise<Report>, 30_000, [slug, month]);
  const table = (title: string, rows: Row[]) => (
    <>
      <h3>{title}</h3>
      {rows.length === 0 ? <p className="muted">No runs.</p> : (
        <table className="table">
          <thead><tr><th scope="col">Name</th><th scope="col">Tokens</th><th scope="col">Cost (API equivalent)</th><th scope="col">Runs</th></tr></thead>
          <tbody>
            {rows.map((r, i) => (
              <tr key={i}><td>{r.name ?? r.key ?? "no project"}</td><td>{fmt(r.tokens)}</td><td>{usd(r.cost_usd)}</td><td>{r.runs}</td></tr>
            ))}
          </tbody>
        </table>
      )}
    </>
  );
  return (
    <section>
      <div className="row wrap">
        <h2>Costs</h2>
        <span className="spacer" />
        <label className="inline">Month <input type="month" value={month} onChange={(e) => e.target.value && setMonth(e.target.value)} /></label>
      </div>
      <ErrorLine error={error} />
      {data && (
        <>
          <p className="big">
            {fmt(data.total?.tokens ?? 0)} tokens · {usd(data.total?.cost_usd ?? 0)} · {data.total?.runs ?? 0} runs
          </p>
          <p className="muted small">Tokens count input, output and cache writes of every model, subagents included. Cost is the CLI's API-equivalent estimate, not a bill.</p>
          <h3>Budgets</h3>
          {data.budgets.length === 0 && <p className="muted">No budgets set.</p>}
          {data.budgets.map((b) => {
            const pct = Math.min(100, Math.round((b.used / b.monthly_tokens) * 100));
            return (
              <div key={`${b.scope}/${b.id}`} className="budget">
                <div className="row small">
                  <span>{b.scope === "company" ? "Company" : `${b.scope} ${b.name ?? b.id.slice(-6)}`}</span>
                  <span className="spacer" />
                  <span>{fmt(b.used)} / {fmt(b.monthly_tokens)} ({pct} %)</span>
                </div>
                <div className="bar" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct}>
                  <div className={pct >= 100 ? "full" : pct >= 80 ? "warn" : ""} style={{ width: `${pct}%` }} />
                </div>
              </div>
            );
          })}
          {table("By agent", data.agents)}
          {table("By project", data.projects)}
          {table("By model", data.models)}
        </>
      )}
    </section>
  );
}
