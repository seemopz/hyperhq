import { useRef, useState } from "react";
import { co } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { usePoll } from "../../poll";
import { Button, Empty, ErrorLine, Field, Modal, Pane, useAction, useToast, when } from "../common";
import { activeText, blockText, reorder, rowAt, settle, type CredStatus, type Credentials } from "./model";
import { Confirm, FormActions, NotAllowed, SectionPane, useCursor } from "./parts";

const KIND = { api_key: "API key", subscription: "subscription" } as const;
const HINT = {
  api_key: "An Anthropic API key from platform.claude.com, billed per use.",
  subscription: "Run `claude setup-token` on a machine with a browser and paste the token. Anthropic's terms expect a subscription to be used by one person as usual; prefer API keys for agents.",
};

function useCredentials() {
  return usePoll(async () => settle(co("GET", "/credentials") as Promise<Credentials>), 15_000, []);
}

/// Admin → Claude access: the company's list, top first, and which credential runs use now.
export function ClaudeAccess() {
  const { data, reload } = useCredentials();
  if (!data) return null;
  if (data.err === "not allowed") return <SectionPane title="claude access"><NotAllowed what="Claude access" /></SectionPane>;
  const c = data.ok;
  return (
    <SectionPane title="claude access" className="flush">
      <p className="muted co-line">Agents run the claude CLI with exactly one of these, trying the list top to bottom. When a credential's credit is used up, it is rate-limited or Anthropic refuses it, runs move to the next one and the inbox says so. Values go in and never come out.</p>
      <ErrorLine error={data.err} />
      {c && <p className="co-line"><strong>{activeText(c.active, when)}</strong></p>}
      {c && <CredentialList list={c.company} dept={null} reload={reload} />}
    </SectionPane>
  );
}

/// The department page's pane: its own list, tried before the company's.
export function DepartmentCredential({ id }: { id: string }) {
  const { data, reload } = useCredentials();
  const d = data?.ok?.departments.find((x) => x.id === id);
  if (!data || data.err === "not allowed") return null;
  return (
    <Pane name="claude" title="claude access" className="full co flush">
      <p className="muted co-line">Runs of this department try these first, then the company's list (Admin → Claude access).</p>
      <ErrorLine error={data.err} />
      {d && <p className="co-line">{activeText(d.active, when)}</p>}
      {d && <CredentialList list={d.list} dept={id} reload={reload} pane="claude" />}
    </Pane>
  );
}

type Popup = { kind: "add" } | { kind: "replace" | "rename" | "remove"; cred: CredStatus };

/// One level's list. Reorder like the Board: j/k cursor, J/K move with undo, a drag handle for mouse
/// and touch, and Move up / Move down buttons.
export function CredentialList({ list, dept, reload, pane }: { list: CredStatus[]; dept: string | null; reload: () => unknown; pane?: string }) {
  // The order shown while a move is saved.
  const [order, setOrder] = useState<string[] | null>(null);
  const rows = order ? order.map((id) => list.find((x) => x.id === id)).filter((x): x is CredStatus => !!x) : list;
  const cursor = useCursor(rows.map((x) => x.id), `cred-${dept ?? "company"}`);
  const [popup, setPopup] = useState<Popup | null>(null);
  const act = useAction();
  const toast = useToast();

  const move = (from: number, to: number, undo = true) => {
    if (to < 0 || to >= rows.length || from === to) return;
    const ids = reorder(rows.map((x) => x.id), from, to);
    const c = rows[from];
    setOrder(ids);
    act.run(() => co("PUT", "/credentials/order", { department_id: dept, ids }), reload).finally(() => setOrder(null));
    if (undo) toast(`${c.label} moved to place ${to + 1}.`, () => move(to, from, false));
  };
  const at = rows.findIndex((x) => x.id === cursor.cur);
  const cur = rows[at];

  // Pointer drag on the handle (mouse and touch): the row under the pointer is the drop place.
  const listEl = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState<{ from: number; over: number } | null>(null);
  const overAt = (y: number) =>
    rowAt([...(listEl.current?.querySelectorAll<HTMLElement>("[data-cred]") ?? [])].map((e) => e.getBoundingClientRect()), y);

  useHotkeys([
    { key: "j/k", text: "select", status: true, pane, run: (k) => cursor.move(k === "j" ? 1 : -1) },
    { key: "J/K", text: "move", status: true, pane, run: (k) => (cur ? move(at, at + (k === "J" ? 1 : -1)) : toast("No credential to move.")) },
    { key: "a", text: "add credential", status: true, pane, run: () => setPopup({ kind: "add" }) },
  ]);

  return (
    <>
      <div className="tools">
        <Button variant="primary" onClick={() => setPopup({ kind: "add" })} data-guide="add-credential">[a] Add credential</Button>
        {rows.length > 1 && <span className="fhint">drag ⠿, or J/K</span>}
      </div>
      <ErrorLine error={act.error} />
      {rows.length === 0 && <Empty title={dept ? "No credentials of its own." : "No credentials yet."} hint={dept ? "Its runs use the company's list." : "Without one, runs use the CLI's own login. Press a to add one."} />}
      <div ref={listEl} role="list" aria-label="Credentials, tried top to bottom">
        {rows.map((x, i) => (
          <div key={x.id} role="listitem" data-cred={x.id} className="co-line co-row row wrap" {...cursor.row(x.id)}
            data-over={drag && drag.over === i && drag.from !== i ? "true" : undefined}>
            <button type="button" className="cred-handle" aria-label={`Drag ${x.label}`} title="drag to reorder"
              onPointerDown={(e) => { e.currentTarget.setPointerCapture(e.pointerId); setDrag({ from: i, over: i }); }}
              onPointerMove={(e) => { if (drag) setDrag({ ...drag, over: overAt(e.clientY) }); }}
              onPointerUp={(e) => { if (drag) { const to = overAt(e.clientY); setDrag(null); move(drag.from, to); } }}
              onPointerCancel={() => setDrag(null)}>⠿</button>
            <span className="fill stack gap2">
              <span><span className="muted">{i + 1}.</span> {x.label} <span className="chip">{KIND[x.kind]}</span></span>
              <span className={x.block ? "warn" : "muted"}>{x.block ? blockText(x.block, when) : `set ${when(x.updated_ms)}`}</span>
            </span>
            <span className="row co-acts">
              <Button size="sm" disabled={i === 0 || act.busy} onClick={() => move(i, i - 1)} aria-label={`Move ${x.label} up`}>↑</Button>
              <Button size="sm" disabled={i === rows.length - 1 || act.busy} onClick={() => move(i, i + 1)} aria-label={`Move ${x.label} down`}>↓</Button>
              {x.block && (
                <Button size="sm" disabled={act.busy} aria-label={`Use ${x.label} again`}
                  onClick={() => act.run(() => co("POST", `/credentials/${x.id}/reset`), async () => { await reload(); toast(`${x.label} is tried again.`); })}>Use again</Button>
              )}
              <Button size="sm" onClick={() => setPopup({ kind: "replace", cred: x })} aria-label={`Replace ${x.label}`}>Replace</Button>
              <Button size="sm" onClick={() => setPopup({ kind: "rename", cred: x })} aria-label={`Rename ${x.label}`}>Rename</Button>
              <Button variant="danger" size="sm" onClick={() => setPopup({ kind: "remove", cred: x })} aria-label={`Remove ${x.label}`}>Remove</Button>
            </span>
          </div>
        ))}
      </div>
      {popup?.kind === "add" && <AddForm dept={dept} close={() => setPopup(null)} done={reload} />}
      {(popup?.kind === "replace" || popup?.kind === "rename") && <EditForm cred={popup.cred} field={popup.kind === "replace" ? "value" : "label"} close={() => setPopup(null)} done={reload} />}
      {popup?.kind === "remove" && (
        <Confirm title={`remove ${popup.cred.label}`} yes="Remove" onClose={() => setPopup(null)}
          onYes={async () => { await co("DELETE", `/credentials/${popup.cred.id}`); await reload(); toast(`${popup.cred.label} removed.`); }}>
          <p>Runs stop using it with their next start. The value cannot be brought back.</p>
        </Confirm>
      )}
    </>
  );
}

function AddForm({ dept, close, done }: { dept: string | null; close: () => void; done: () => unknown }) {
  const [kind, setKind] = useState<"api_key" | "subscription">("api_key");
  const [label, setLabel] = useState("");
  const [value, setValue] = useState("");
  const act = useAction();
  const toast = useToast();
  return (
    <Modal title="add credential" onClose={close} narrow>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(() => co("POST", "/credentials", { kind, value, label: label.trim() || undefined, department_id: dept ?? undefined }),
          async () => { await done(); toast("Credential added at the end of the list."); close(); });
      }}>
        <Field label="Kind" hint={HINT[kind]}>
          <select value={kind} onChange={(e) => setKind(e.target.value as "api_key" | "subscription")}>
            <option value="api_key">API key</option>
            <option value="subscription">subscription token</option>
          </select>
        </Field>
        <Field label="Label" hint="Optional; e.g. API key 2 or Team account.">
          <input value={label} onChange={(e) => setLabel(e.target.value)} maxLength={60} autoComplete="off" />
        </Field>
        <Field label="Value" hint="Stored encrypted. It is never shown again, not even to admins.">
          <input type="password" value={value} onChange={(e) => setValue(e.target.value)} required autoComplete="new-password" autoFocus />
        </Field>
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save="Add" close={close} />
      </form>
    </Modal>
  );
}

function EditForm({ cred, field, close, done }: { cred: CredStatus; field: "value" | "label"; close: () => void; done: () => unknown }) {
  const [text, setText] = useState(field === "label" ? cred.label : "");
  const act = useAction();
  const toast = useToast();
  return (
    <Modal title={`${field === "value" ? "replace" : "rename"} ${cred.label}`} onClose={close} narrow>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(() => co("PATCH", `/credentials/${cred.id}`, { [field]: text }), async () => { await done(); toast(field === "value" ? `${cred.label} replaced.` : "Renamed."); close(); });
      }}>
        {field === "value"
          ? (
            <Field label="Value" hint="Stored encrypted and never shown again. A new value also ends a used-up state.">
              <input type="password" value={text} onChange={(e) => setText(e.target.value)} required autoComplete="new-password" autoFocus />
            </Field>
          )
          : (
            <Field label="Label">
              <input value={text} onChange={(e) => setText(e.target.value)} required maxLength={60} autoComplete="off" autoFocus />
            </Field>
          )}
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save={field === "value" ? "Replace value" : "Rename"} close={close} />
      </form>
    </Modal>
  );
}
