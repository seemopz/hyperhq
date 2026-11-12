import { useState } from "react";
import { api } from "../api";
import { usePoll } from "../poll";
import { Button, Empty, ErrorLine, Field, Pane, Row, Rows, Spinner, useAction, useToast, when } from "./common";
import { NotifyTransports } from "./SystemNotify";

export interface Notice { id: number; key: string; kind: string; title: string; body: string; created_ms: number; resolved_ms: number | null; resolved_by: string | null }
export interface Version { version: string; status: "active" | "previous" | "failed"; installed_ms: number; checked_ms: number | null; detail: string | null }
export interface Job { version: string; state: "running" | "ok" | "failed"; error: string | null; started_ms: number }
export interface Overview {
  notices: Notice[];
  cli: { versions: Version[]; latest: string | null; checked_ms: number | null; check_error: string | null; checks: boolean; token_set_ms: number | null; job: Job | null };
}

const STATUS_CLASS: Record<Version["status"], string> = { active: "ok", previous: "", failed: "danger" };
const CHANGELOG = "https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md";

/// Count of open notices, for the nav.
export async function openNotices(): Promise<number> {
  return (await api<Overview>("GET", "/api/system")).notices.filter((n) => !n.resolved_ms).length;
}

/// The version an Install button offers: the latest one unless it is already in use.
export function installable(cli: Overview["cli"]): string | null {
  const v = cli.latest;
  if (!v || cli.job?.state === "running") return null;
  return cli.versions.some((x) => x.version === v && x.status !== "failed") ? null : v;
}

/// The version a rollback returns to: the previous one most recently active.
export function rollbackTarget(versions: Version[]): string | null {
  const prev = versions.filter((v) => v.status === "previous").sort((a, b) => (b.checked_ms ?? 0) - (a.checked_ms ?? 0));
  return prev[0]?.version ?? null;
}

/// The System inbox: notices about the instance and its claude CLI (Owner only).
export function System() {
  // Fast enough to follow an install, which runs for minutes in the front.
  const { data, error, reload } = usePoll(() => api<Overview>("GET", "/api/system"), 5_000, []);
  const act = useAction();
  const toast = useToast();
  if (!data) return <Pane h1 title="system" className="full"><ErrorLine error={error} />{!error && <p className="muted">Loading…</p>}</Pane>;
  const { cli } = data;
  const open = data.notices.filter((n) => !n.resolved_ms);
  const done = data.notices.filter((n) => n.resolved_ms);
  const offer = installable(cli);
  const back = rollbackTarget(cli.versions);
  const install = (version: string) => act.run(() => api("POST", "/api/system/cli/install", { version }), () => { toast(`Installing ${version}…`); return reload(); });
  const dismiss = (n: Notice) => act.run(() => api("POST", `/api/system/notices/${n.id}/dismiss`), reload);
  const rollback = () => act.run(() => api<{ active: string }>("POST", "/api/system/cli/rollback").then((r) => toast(`${r.active} is active again.`)), reload);
  const check = () => act.run(() => api("POST", "/api/system/cli/check"), reload);
  return (
    <>
      <Pane h1 name="notices" title="system" className="full">
        <p className="muted">Notices about this instance. Only the Owner sees them; each also reaches you once on your notification channels.</p>
        <ErrorLine error={error ?? act.error} />
        {open.length ? (
          <Rows>
            {open.map((n) => {
              const version = n.kind === "cli_update" ? n.key.split(":")[1] : null;
              return (
                <Row key={n.id} leading={<span className="chip vio">{n.kind === "cli_update" ? "CLI update" : n.kind}</span>} title={n.title} meta={when(n.created_ms)}
                  trailing={<span className="row">
                    {version && version === offer && <Button variant="primary" size="sm" disabled={act.busy || !cli.token_set_ms} onClick={() => install(version)}>Install</Button>}
                    <Button size="sm" disabled={act.busy} onClick={() => dismiss(n)}>Dismiss</Button>
                  </span>}>
                  <p className="muted">{n.body} {version && <a href={CHANGELOG} target="_blank" rel="noreferrer">Changelog</a>}</p>
                </Row>
              );
            })}
          </Rows>
        ) : <Empty title="Nothing waits for you here." hint="New claude CLI versions show up here." />}
        {done.length > 0 && (
          <details className="more">
            <summary>Done ({done.length})</summary>
            <Rows>
              {done.map((n) => <Row key={n.id} title={<span className="muted">{n.title}</span>} meta={`${when(n.resolved_ms)} · ${resolvedBy(n.resolved_by)}`} />)}
            </Rows>
          </details>
        )}
      </Pane>
      <Pane name="cli" title="claude cli" className="full">
        <div className="row wrap">
          <span className="fill muted">
            {!cli.checks ? "Version checks are off (cli_latest is empty)."
              : cli.checked_ms ? <>Latest <span className="vio">{cli.latest ?? "unknown"}</span>, checked {when(cli.checked_ms)}. Checked daily; nothing is installed without a click.</>
              : "Not checked yet."}
          </span>
          {cli.checks && <Button size="sm" disabled={act.busy} onClick={check}>Check now</Button>}
        </div>
        {cli.check_error && <p className="error">{cli.check_error}</p>}
        {cli.job && <JobLine job={cli.job} />}
        <Rows>
          {offer && !open.some((n) => n.key === `cli_update:${offer}`) && (
            <Row leading={<span className="chip">available</span>} title={<code>{offer}</code>}
              trailing={<Button variant="primary" size="sm" disabled={act.busy || !cli.token_set_ms} onClick={() => install(offer)}>Install</Button>} />
          )}
          {cli.versions.map((v) => (
            <Row key={v.version} leading={<span className={`chip ${STATUS_CLASS[v.status]}`}>{v.status}</span>} title={<code>{v.version}</code>}
              meta={v.status === "failed" ? `probe failed ${when(v.checked_ms)}` : `installed ${when(v.installed_ms)}`}
              trailing={v.version === back ? <Button size="sm" disabled={act.busy || cli.job?.state === "running"} onClick={rollback}>Roll back</Button> : undefined}>
              {v.status === "failed" && v.detail && <p className="error">{v.detail}</p>}
            </Row>
          ))}
        </Rows>
        {!cli.versions.length && <p className="muted">No managed version yet: runs use the configured <code>claude_bin</code>. Install one to manage it here.</p>}
      </Pane>
      <ProbeToken setMs={cli.token_set_ms} done={reload} />
      <NotifyTransports />
    </>
  );
}

function resolvedBy(who: string | null): string {
  if (!who) return "done";
  if (who === "system:newer") return "superseded by a newer version";
  return `by ${who.replace(/^human:/, "")}`;
}

function JobLine({ job }: { job: Job }) {
  if (job.state === "running") return <p className="vio"><Spinner /> Installing {job.version} and testing it with a short run…</p>;
  if (job.state === "ok") return <p className="ok">{job.version} is installed and active. Workers switch within a minute.</p>;
  return <p className="error">{job.version} was not activated: {job.error}</p>;
}

/// The credential of the test run every install must pass. Write-only.
function ProbeToken({ setMs, done }: { setMs: number | null; done: () => unknown }) {
  const [token, setToken] = useState("");
  const act = useAction();
  const toast = useToast();
  const save = () => act.run(() => api("PUT", "/api/system/cli/token", { token }), () => { setToken(""); toast("Probe token saved."); return done(); });
  return (
    <Pane name="token" title="probe token" className="full" onSubmit={save}>
      <p className="muted">
        A new version only goes live after a short test run, which needs a Claude credential: a <code>claude setup-token</code> token or an API key.
        {" "}{setMs ? <>Set {when(setMs)}.</> : <span className="warn">Not set: Install needs it.</span>}
      </p>
      <Field label={setMs ? "Replace token" : "Token"} hint="Stored on the server, readable only by HyperHQ, never shown again.">
        <input type="password" autoComplete="off" spellCheck={false} required value={token} onChange={(e) => setToken(e.target.value)} />
      </Field>
      <ErrorLine error={act.error} />
      <div><Button type="submit" variant="primary" disabled={act.busy || !token.trim()}>Save</Button></div>
    </Pane>
  );
}
