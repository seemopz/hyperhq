import { co } from "../../api";
import { usePoll } from "../../poll";
import { Button, ErrorLine, useAction, useShell } from "../common";
import { connectorSecrets, grantsOf, isCredential, type Connector, type Grant, type Secret } from "./model";

/// What a department or project may use: a run gets a secret or connector of its agent only if its task's
/// department or project was granted it. Admins grant and remove; a change saves at once.
export function Grants({ scope, id }: { scope: "department" | "project"; id: string }) {
  const admin = useShell().role === "admin";
  const { data, error, reload } = usePoll(
    async () => {
      const [grants, connectors, secrets] = await Promise.all([
        co("GET", "/grants") as Promise<Grant[]>,
        co("GET", "/connectors") as Promise<Connector[]>,
        admin ? (co("GET", "/secrets") as Promise<Secret[]>).catch(() => [] as Secret[]) : [],
      ]);
      return { grants, connectors, secrets };
    },
    0,
    [scope, id],
  );
  const act = useAction();
  const call = (method: string, kind: string, name: string) =>
    act.run(() => co(method, `/grants/${scope}/${id}/${kind}/${encodeURIComponent(name)}`), reload);
  // A granted connector brings the secrets it refers to; only admins get to see which.
  const brings = (name: string) => {
    const k = data?.connectors.find((x) => x.name === name);
    const s = k ? connectorSecrets(k) : [];
    return s.length ? ` with ${s.length === 1 ? "secret" : "secrets"} ${s.join(", ")}` : "";
  };
  return (
    <div className="stack gap2">
      <p className="muted">
        A run gets a secret or connector of its agent only if the task's department or project was granted it.
        A connector brings the secrets it refers to.
      </p>
      <ErrorLine error={error ?? act.error} />
      {data && (["secret", "connector"] as const).map((kind) => {
        const has = grantsOf(data.grants, scope, id, kind);
        const free = (kind === "secret" ? data.secrets : data.connectors).map((x) => x.name).filter((n) => !has.includes(n) && !isCredential(n));
        return (
          <div key={kind} className="stack gap2" role="group" aria-label={`Granted ${kind}s`}>
            {has.length === 0 && <span className="co-line muted">No {kind}s granted.</span>}
            {has.map((n) => (
              <div key={n} className="co-line row wrap">
                <span className="fill">{kind} <span className="vio">{n}</span>{kind === "connector" && <span className="muted">{brings(n)}</span>}</span>
                {admin && <Button size="sm" disabled={act.busy} aria-label={`Remove ${kind} ${n}`} onClick={() => call("DELETE", kind, n)}>Remove</Button>}
              </div>
            ))}
            {admin && free.length > 0 && (
              <select aria-label={`Grant a ${kind}`} value="" disabled={act.busy} onChange={(e) => call("PUT", kind, e.target.value)}>
                <option value="">grant a {kind}…</option>
                {free.map((n) => <option key={n} value={n}>{n}{kind === "connector" ? brings(n) : ""}</option>)}
              </select>
            )}
          </div>
        );
      })}
    </div>
  );
}
