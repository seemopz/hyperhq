import { useState } from "react";
import { co } from "../../api";
import { usePoll } from "../../poll";
import { Button, ErrorLine, Field, Leader, Modal, Pane, useAction, useToast, when } from "../common";
import { activeText, blockText, credLabel, settle, type CredStatus, type Credentials } from "./model";
import { Confirm, FormActions, NotAllowed, SectionPane } from "./parts";

const KINDS: [kind: string, name: string, title: string, hint: string][] = [
  ["api_key", "ANTHROPIC_API_KEY", "API key", "An Anthropic API key from platform.claude.com, billed per use."],
  ["subscription", "CLAUDE_CODE_OAUTH_TOKEN", "Subscription", "Run `claude setup-token` on a machine with a browser and paste the token. Anthropic's terms expect individual use of a subscription; prefer the API key for agents."],
];

function useCredentials() {
  return usePoll(async () => settle(co("GET", "/credentials") as Promise<Credentials>), 15_000, []);
}

/// Company → claude access: the two company credentials, their order, and which one runs use now.
export function ClaudeAccess() {
  const { data, reload } = useCredentials();
  const [form, setForm] = useState<{ path: string; title: string; replace: boolean } | null>(null);
  const [removing, setRemoving] = useState<{ path: string; title: string } | null>(null);
  const act = useAction();
  const toast = useToast();
  if (!data) return null;
  if (data.err === "not allowed") return <SectionPane title="claude access"><NotAllowed what="Claude access" /></SectionPane>;
  const c = data.ok;
  const status = (name: string) => c?.company.find((s) => s.name === name);
  return (
    <SectionPane title="claude access">
      <div className="stack">
        <p className="muted">Agents run the claude CLI with exactly one of these. When a run finds the API credit used up, runs move to the next one and the inbox says so. Values go in and never come out.</p>
        <ErrorLine error={data.err ?? act.error} />
        {c && <p><strong>{activeText(c.active, when)}</strong></p>}
        {c && (
          <Field label="Order" hint="Which one runs try first. One that is not set is skipped.">
            <select value={c.order} disabled={act.busy}
              onChange={(e) => act.run(() => co("PUT", "/settings/credential_order", { value: e.target.value }), reload)}>
              <option value="api_key,subscription">API key first, then subscription</option>
              <option value="subscription,api_key">subscription first, then API key</option>
            </select>
          </Field>
        )}
        {KINDS.map(([kind, name, title, hint]) => (
          <CredentialLine key={kind} title={title} hint={hint} status={status(name)} busy={act.busy}
            set={(replace) => setForm({ path: `/credentials/${kind}`, title, replace })}
            remove={() => setRemoving({ path: `/credentials/${kind}`, title })}
            reset={() => act.run(() => co("POST", "/credentials/reset", { name }), async () => { await reload(); toast(`${title} is tried again.`); })} />
        ))}
      </div>
      {form && <CredentialForm {...form} close={() => setForm(null)} done={reload} />}
      {removing && (
        <Confirm title={`remove ${removing.title.toLowerCase()}`} yes="Remove" onClose={() => setRemoving(null)}
          onYes={async () => { await co("DELETE", removing.path); await reload(); toast(`${removing.title} removed.`); }}>
          <p>Runs stop using it with their next start. The value cannot be brought back.</p>
        </Confirm>
      )}
    </SectionPane>
  );
}

/// The department page's pane: its own API key, which its runs use before the company's.
export function DepartmentCredential({ id }: { id: string }) {
  const { data, reload } = useCredentials();
  const [form, setForm] = useState(false);
  const [removing, setRemoving] = useState(false);
  const act = useAction();
  const toast = useToast();
  const d = data?.ok?.departments.find((x) => x.id === id);
  if (!data || data.err === "not allowed") return null;
  const path = `/departments/${encodeURIComponent(id)}/credential`;
  return (
    <Pane name="claude" title="claude access" className="full co">
      <div className="stack">
        <ErrorLine error={data.err ?? act.error} />
        {d && <p>{activeText(d.active, when)}</p>}
        <CredentialLine title="Department API key" hint="Runs of this department use it before the company's credentials, and fall back to them when its credit is used up."
          status={d?.key} busy={act.busy} set={() => setForm(true)} remove={() => setRemoving(true)}
          reset={() => d && act.run(() => co("POST", "/credentials/reset", { name: d.key.name }), reload)} />
      </div>
      {form && <CredentialForm path={path} title="Department API key" replace={!!d?.key.stored} close={() => setForm(false)} done={reload} />}
      {removing && (
        <Confirm title="remove the department's API key" yes="Remove" onClose={() => setRemoving(false)}
          onYes={async () => { await co("DELETE", path); await reload(); toast("Department API key removed."); }}>
          <p>Its runs use the company's credentials from their next start. The value cannot be brought back.</p>
        </Confirm>
      )}
    </Pane>
  );
}

export function CredentialLine(
  { title, hint, status, busy, set, remove, reset }:
  { title: string; hint: string; status: CredStatus | undefined; busy: boolean; set: (replace: boolean) => void; remove: () => void; reset: () => void },
) {
  const stored = !!status?.stored;
  return (
    <div className="co-line row wrap">
      <span className="fill stack gap2">
        <Leader label={title}>
          {!stored ? <span className="muted">not set</span>
            : status?.block ? <span className="warn">{blockText(status, when).replace(`${credLabel(status.name)}: `, "")}</span>
            : <>set {when(status?.updated_ms)}</>}
        </Leader>
        <span className="hint">{hint}</span>
      </span>
      <span className="row co-acts">
        {status?.block?.state === "exhausted" && <Button size="sm" disabled={busy} onClick={reset} aria-label={`Use ${title} again`}>Use again</Button>}
        <Button size="sm" variant={stored ? undefined : "primary"} onClick={() => set(stored)} aria-label={`${stored ? "Replace" : "Set"} ${title}`}>{stored ? "Replace" : "Set"}</Button>
        {stored && <Button variant="danger" size="sm" onClick={remove} aria-label={`Remove ${title}`}>Remove</Button>}
      </span>
    </div>
  );
}

function CredentialForm({ path, title, replace, close, done }: { path: string; title: string; replace: boolean; close: () => void; done: () => unknown }) {
  const [value, setValue] = useState("");
  const act = useAction();
  const toast = useToast();
  return (
    <Modal title={`${replace ? "replace" : "set"} ${title.toLowerCase()}`} onClose={close} narrow>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(() => co("PUT", path, { value }), async () => { await done(); toast(`${title} ${replace ? "replaced" : "set"}.`); close(); });
      }}>
        <Field label="Value" hint="Stored encrypted. It is never shown again, not even to admins. A new value also ends a used-up state.">
          <input type="password" value={value} onChange={(e) => setValue(e.target.value)} required autoComplete="new-password" autoFocus />
        </Field>
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save={replace ? "Replace value" : "Set"} close={close} />
      </form>
    </Modal>
  );
}
