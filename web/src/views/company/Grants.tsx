import { co } from "../../api";
import { usePoll } from "../../poll";
import { Button, ErrorLine, useAction, useShell } from "../common";
import { connectorSecrets, grantable, grantsOf, type Connector, type Gate, type Grant, type Secret } from "./model";

/// What a department (secrets and connectors) or a project (connectors) was granted. Admins grant and
/// remove; a change saves at once.
export function Grants({ scope, id }: { scope: "department" | "project"; id: string }) {
  const admin = useShell().role === "admin";
  const { data, error, reload } = usePoll(
    async () => {
      const secretsHere = admin && scope === "department";
      const [grants, connectors, secrets, gates] = await Promise.all([
        co("GET", "/grants") as Promise<Grant[]>,
        co("GET", "/connectors") as Promise<Connector[]>,
        secretsHere ? (co("GET", "/secrets") as Promise<Secret[]>).catch(() => [] as Secret[]) : [],
        secretsHere ? (co("GET", "/gates") as Promise<Gate[]>).catch(() => [] as Gate[]) : [],
      ]);
      return { grants, connectors, secrets, gates };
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
        {scope === "department" && "A secret granted here reaches this department's agents only in its tasks, not in chats; personal agents never get it. "}
        An agent gets a connector it lists only if the task's department or project was granted it.
        A connector brings the secrets it refers to.
      </p>
      <ErrorLine error={error ?? act.error} />
      {data && (scope === "department" ? ["secret", "connector"] : ["connector"]).map((kind) => {
        const has = grantsOf(data.grants, scope, id, kind);
        const all = kind === "secret" ? data.secrets.filter((x) => grantable(x.name, data.gates)) : data.connectors;
        const free = all.map((x) => x.name).filter((n) => !has.includes(n));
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
