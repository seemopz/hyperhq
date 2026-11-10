import { useEffect, useRef, useState, type ReactNode } from "react";
import { Button, ErrorLine, Modal, Pane, useAction, useShell } from "../common";
import { step } from "./model";

/// The one pane of a company page: `<title>`, and the caller's role when it is not admin.
export function SectionPane({ title, className, children }: { title: ReactNode; className?: string; children: ReactNode }) {
  const { role } = useShell();
  return (
    <Pane name="section" h1 className={`full co ${className ?? ""}`}
      title={<>{title}{role === "admin" ? null : <span className="co-sub"> · you are {role}</span>}</>}>
      {children}
    </Pane>
  );
}

export const NotAllowed = ({ what, owner }: { what: string; owner?: boolean }) => <p className="alert" role="alert">not allowed: {what}, for {owner ? "the Owner" : "company admins"} only.</p>;

/// Asks before an action that cannot be undone; the popup stays open with the error when it fails.
export function Confirm({ title, yes, onYes, onClose, children }: { title: string; yes: string; onYes: () => Promise<unknown>; onClose: () => void; children: ReactNode }) {
  const act = useAction();
  return (
    <Modal title={title} onClose={onClose} narrow>
      <div className="stack">
        {children}
        <ErrorLine error={act.error} />
        <div className="row wrap">
          <Button variant="danger" disabled={act.busy} onClick={() => act.run(onYes, onClose)}>{yes}</Button>
          <Button onClick={onClose} autoFocus>Cancel</Button>
        </div>
      </div>
    </Modal>
  );
}

/// A j/k cursor over rows with ids: the selection follows its row; when the row is gone the one now at its place is selected.
/// `row(id)` spreads onto the row element; moving focuses it, focusing anything inside selects it.
export function useCursor(ids: string[], name: string) {
  const [sel, setSel] = useState<{ id: string | null; i: number }>({ id: null, i: 0 });
  const found = sel.id === null ? -1 : ids.indexOf(sel.id);
  const at = found >= 0 ? found : Math.min(sel.i, Math.max(0, ids.length - 1));
  const cur = ids[at] ?? null;
  const focus = useRef(false);
  useEffect(() => {
    if (!focus.current) return;
    focus.current = false;
    if (cur) document.querySelector<HTMLElement>(`[data-row="${CSS.escape(`${name}:${cur}`)}"]`)?.focus();
  });
  const move = (dir: number) => {
    const i = step(ids.length, at, dir);
    if (ids[i] === undefined) return;
    setSel({ id: ids[i], i });
    focus.current = true;
  };
  const row = (id: string) => ({
    "data-row": `${name}:${id}`,
    "aria-current": id === cur,
    tabIndex: -1,
    onFocus: () => setSel({ id, i: ids.indexOf(id) }),
  });
  return { cur, move, row };
}

/// Fields of a popup form and its Save / Cancel row.
export function FormActions({ busy, save, close, children }: { busy: boolean; save: string; close: () => void; children?: ReactNode }) {
  return (
    <div className="row wrap full">
      <Button variant="primary" type="submit" disabled={busy}>{save}</Button>
      <Button onClick={close}>Cancel</Button>
      {children}
    </div>
  );
}
