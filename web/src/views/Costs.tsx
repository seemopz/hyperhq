import { useEffect, useRef, useState } from "react";
import { co, type Department, type Project } from "../api";
import { useHotkeys } from "../hotkeys";
import { href } from "../router";
import { usePoll } from "../poll";
import { Button, Empty, ErrorLine, Field, Leader, Modal, Pane, useAction, useDraft, usePhone, useToast } from "./common";
import "./Costs.css";

export interface Usage { key: string | null; name: string | null; tokens: number; cost_usd: number; runs: number }
export interface Budget { scope: string; id: string; name?: string | null; monthly_tokens: number; used: number }
export interface Report { month: string; total: Usage | null; agents: Usage[]; projects: Usage[]; departments: Usage[]; models: Usage[]; credentials: Usage[]; budgets: Budget[] }

/// 950 → "950", 12_345 → "12.3k", 5_000_000 → "5.0M": short enough for a phone row; the exact count is in the title.
export const tok = (n: number) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${(n / 1e3).toFixed(1)}k` : String(n));
export const usd = (n: number) => `$${n.toFixed(2)}`;
export const percent = (part: number, whole: number) => (whole > 0 ? Math.round((part / whole) * 100) : 0);
/// Block bar; decoration only, the percentage always stands next to it as text.
export function blocks(pct: number, n: number): string {
  const f = Math.max(0, Math.min(n, Math.round((pct / 100) * n)));
  return "█".repeat(f) + "░".repeat(n - f);
}

export function thisMonth(now = new Date()): string {
  return `${now.getUTCFullYear()}-${String(now.getUTCMonth() + 1).padStart(2, "0")}`;
}
/// `start` ("YYYY-MM") and the `n - 1` months before it, newest first.
export function months(start: string, n: number): string[] {
  const [y, m] = start.split("-").map(Number);
  return Array.from({ length: n }, (_, i) => thisMonth(new Date(Date.UTC(y, m - 1 - i, 1))));
}
export const monthName = (m: string, style: "long" | "short" = "long") =>
  new Date(`${m}-01T00:00:00Z`).toLocaleDateString("en-US", style === "long" ? { month: "long", year: "numeric", timeZone: "UTC" } : { month: "short", timeZone: "UTC" });

/// Usage is always visible (anti-goal 3): key figures, budgets, and tokens and cost by agent, project, department, model and credential.
export function Costs() {
  const call = co;
  const toast = useToast();
  const phone = usePhone();
  const [month, setMonth] = useState(() => thisMonth());
  const [current, before] = months(month, 2);
  const now = month === thisMonth();
  const { data, error, reload } = usePoll(async () => {
    const [cur, prev] = await Promise.all([
      call("GET", `/usage?month=${current}`) as Promise<Report>,
      (call("GET", `/usage?month=${before}`) as Promise<Report>).catch(() => null),
    ]);
    return { cur, prev };
  }, 30_000, [month]);
  const [budgeting, setBudgeting] = useState(false);
  const monthRef = useRef<HTMLSelectElement>(null);
  useHotkeys([
    { key: "m", text: "month", status: true, run: () => monthRef.current?.focus() },
    { key: "b", text: "set budget", status: true, run: () => setBudgeting(true) },
  ]);

  const act = useAction();
  const remove = (b: Budget, label: string) =>
    act.run(() => call("DELETE", `/budgets/${b.scope}/${b.id}`), reload).then((ok) => {
      if (ok) toast(`Budget for ${label} removed.`, () => act.run(() => call("PUT", `/budgets/${b.scope}/${b.id}`, { monthly_tokens: b.monthly_tokens }), reload));
    });

  const r = data?.cur;
  const total = r?.total ?? { key: null, name: null, tokens: 0, cost_usd: 0, runs: 0 };
  const was = data?.prev?.total ?? null;
  const per = (u: Usage) => (u.runs ? u.cost_usd / u.runs : 0);
  // The running month against a whole one would mislead (there are no daily figures): it shows last month's figure instead.
  const delta = (a: number, b: number | undefined, show: string) => {
    if (!was || !b) return <span className="muted">no figures for {monthName(before, "short")}</span>;
    if (now) return <span className="muted">{monthName(before, "short")}: {show}</span>;
    const d = Math.round((a / b - 1) * 100);
    return <span className="muted"><span aria-hidden="true">{d > 0 ? "▲" : d < 0 ? "▼" : "="}</span> {d > 0 ? "+" : ""}{d} % vs {monthName(before, "short")}</span>;
  };
  const kpi = (name: string, value: string, d: React.ReactNode, cls = "") => (
    <div className="kpi"><span className="muted">{name}</span><span className={`kv ${cls}`}>{value}</span>{d}</div>
  );
  const agentLink = (u: { key: string | null; name?: string | null }) =>
    u.key ? <a className="vio" href={href({ view: "agent", id: u.key })}>{u.name ?? u.key}</a> : <span>{u.name ?? "agent"}</span>;

  return (
    <>
      <Pane name="total" h1 title={`costs · ${now ? "this month" : monthName(month)}`} className="full">
        <div className="tools">
          <select ref={monthRef} aria-label="Month" value={month} onChange={(e) => setMonth(e.target.value)}>
            {months(thisMonth(), 12).map((m) => <option key={m} value={m}>{monthName(m)}</option>)}
          </select>
          <span className="hint fill chint">Tokens count input, output and cache writes of every model, subagents included. Cost is the CLI's API-equivalent estimate, not a bill.</span>
        </div>
        <ErrorLine error={error} />
        {r && (
          <div className="kpis">
            {kpi("tokens", tok(total.tokens), delta(total.tokens, was?.tokens, tok(was?.tokens ?? 0)), "vio")}
            {kpi("cost", usd(total.cost_usd), delta(total.cost_usd, was?.cost_usd, usd(was?.cost_usd ?? 0)))}
            {kpi("runs", String(total.runs), delta(total.runs, was?.runs, String(was?.runs ?? 0)))}
            {kpi("avg per run", usd(per(total)), delta(per(total), was ? per(was) : undefined, usd(was ? per(was) : 0)))}
          </div>
        )}
      </Pane>
      <Pane name="budgets" title="budgets" className="half">
        <div className="tools">
          <span className="hint fill chint">Runs stop when a budget reaches 100 %. Agent budgets are set on the agent's page.</span>
          <Button onClick={() => setBudgeting(true)}>[b] Set a budget</Button>
        </div>
        {!now && <p className="dim">Today's limits against what {monthName(month)} used.</p>}
        {r && (r.budgets.length ? (
          <ul className="plain cbudgets">
            {r.budgets.map((b) => {
              const label = b.scope === "company" ? "the company" : b.name ?? b.id.slice(-6);
              const pct = percent(b.used, b.monthly_tokens);
              return (
                <li key={`${b.scope}/${b.id}`} className="stack">
                  <Leader label={b.scope === "company" ? "Company" : <>{b.scope} {b.scope === "agent" ? agentLink({ key: b.id, name: b.name }) : <span className="vio">{label}</span>}</>}>
                    <span title={`${b.used.toLocaleString()} of ${b.monthly_tokens.toLocaleString()} tokens`}>{tok(b.used)} / {tok(b.monthly_tokens)} tokens ({pct} %)</span>
                  </Leader>
                  <div className="row">
                    <span className={`cbar ${!now ? "past" : pct >= 80 ? "warn" : ""}`} role="progressbar" aria-label={`Budget used: ${label}`}
                      aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.min(100, pct)}>
                      <span aria-hidden="true">{blocks(pct, phone ? 22 : 40)}</span>
                    </span>
                    {pct >= 100 && <span className="danger">full</span>}
                    {b.scope !== "agent" && (
                      <Button variant="danger" size="sm" className="push" disabled={act.busy} onClick={() => remove(b, label)}>Remove</Button>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>
        ) : <Empty title="No budgets set." />)}
        <ErrorLine error={act.error} />
      </Pane>
      {r && (
        <>
          <Pane name="agents" title="by agent" className="half">
            <CostTable title="Name" what="agent" rows={r.agents} name={agentLink} />
          </Pane>
          <Pane name="projects" title="by project" className="half">
            <CostTable title="Name" what="project" rows={r.projects} name={(u) => u.name ?? (u.key ? u.key.slice(-6) : "no project")} />
          </Pane>
          <Pane name="departments" title="by department" className="half">
            <CostTable title="Name" what="department" rows={r.departments} name={(u) => u.name ?? (u.key ? "deleted department" : "no department")} />
          </Pane>
          <Pane name="models" title="by model" className="half">
            <CostTable title="Model" what="model" rows={r.models} name={(u) => u.name ?? u.key ?? "unknown"} />
          </Pane>
          <Pane name="credentials" title="by credential" className="half">
            <CostTable title="Credential" what="credential" rows={r.credentials} name={(u) => u.name ?? "none or removed"} />
          </Pane>
        </>
      )}
      {budgeting && <BudgetForm close={() => setBudgeting(false)} done={reload} />}
    </>
  );
}

/// One usage group as a table with a share bar and a sum line (no shares when the group has no tokens); on phones each row is a compact card (Costs.css).
export function CostTable({ title, what, rows, name }: { title: string; what: string; rows: Usage[]; name: (u: Usage) => React.ReactNode }) {
  if (!rows.length) return <Empty title="No runs in this month." />;
  const sum = rows.reduce((a, u) => ({ tokens: a.tokens + u.tokens, cost_usd: a.cost_usd + u.cost_usd, runs: a.runs + u.runs }), { tokens: 0, cost_usd: 0, runs: 0 });
  const cells = (u: Omit<Usage, "key" | "name">, share: React.ReactNode) => (
    <>
      <td className="num" data-th="tokens" title={`${u.tokens.toLocaleString()} tokens`}>{tok(u.tokens)}</td>
      <td data-th="share">{sum.tokens > 0 ? share : "—"}</td>
      <td className="num" data-th="cost">{usd(u.cost_usd)}</td>
      <td className="num" data-th="runs">{u.runs}</td>
    </>
  );
  return (
    <div className="cscroll" tabIndex={0} role="region" aria-label={`Costs by ${what}`}>
      <table className="costtab">
        <thead><tr><th scope="col">{title}</th><th scope="col" className="num">Tokens</th><th scope="col">Share</th><th scope="col" className="num">Cost</th><th scope="col" className="num">Runs</th></tr></thead>
        <tbody>
          {rows.map((u, i) => {
            const s = percent(u.tokens, sum.tokens);
            return <tr key={u.key ?? `none-${i}`}><td>{name(u)}</td>{cells(u, <><span className="cbar" aria-hidden="true">{blocks(s, 10)}</span> {s} %</>)}</tr>;
          })}
        </tbody>
        <tfoot><tr><td>Total</td>{cells(sum, "100 %")}</tr></tfoot>
      </table>
    </div>
  );
}

/// Monthly token limits for the company, a department or a project (spec §13); agents' limits live in their AGENT.md.
function BudgetForm({ close, done }: { close: () => void; done: () => void }) {
  const [projects, setProjects] = useState<Project[]>([]);
  const [departments, setDepartments] = useState<Department[]>([]);
  const [scope, setScope] = useDraft(`budget-scope`, "company/company");
  const [tokens, setTokens] = useDraft(`budget-tokens`);
  const [bad, setBad] = useState(false);
  const act = useAction();
  const toast = useToast();
  // Projects and departments load only once the form opens.
  useEffect(() => {
    (co("GET", "/projects") as Promise<Project[]>).then(setProjects).catch(() => {});
    (co("GET", "/departments") as Promise<Department[]>).then(setDepartments).catch(() => {});
  }, []);
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    const n = tokens.trim();
    if (!/^[1-9][0-9]*$/.test(n)) return setBad(true);
    act.run(() => co("PUT", `/budgets/${scope}`, { monthly_tokens: Number(n) }), () => {
      setTokens("");
      setScope("");
      close();
      toast(`Budget set: ${tok(Number(n))} tokens a month.`);
      return done();
    });
  };
  return (
    <Modal title="set a budget" onClose={close} narrow>
      <form className="grid2" onSubmit={submit} noValidate>
        <Field label="For">
          <select value={scope} onChange={(e) => setScope(e.target.value)}>
            <option value="company/company">the company</option>
            {departments.map((d) => <option key={d.id} value={`department/${d.id}`}>department {d.name}</option>)}
            {projects.map((p) => <option key={p.id} value={`project/${p.id}`}>project {p.name}</option>)}
          </select>
        </Field>
        <Field label="Tokens a month" hint={bad ? undefined : "A whole number, e.g. 5000000."}>
          <input inputMode="numeric" autoComplete="off" value={tokens} aria-invalid={bad} aria-describedby={bad ? "bf-bad" : undefined}
            onChange={(e) => { setTokens(e.target.value); setBad(false); }} />
          {bad && <span className="hint error" id="bf-bad">Enter a whole number above 0, e.g. 5000000.</span>}
        </Field>
        <ErrorLine error={act.error} />
        <div className="row wrap full">
          <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
          <Button onClick={close}>Cancel</Button>
        </div>
      </form>
    </Modal>
  );
}
