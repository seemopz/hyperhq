import { useState, type ButtonHTMLAttributes, type FormEvent, type ReactNode } from "react";

/// Links go somewhere, buttons do something: every action is one of these four.
export function Button(
  { variant = "secondary", size, className, type = "button", ...rest }:
  ButtonHTMLAttributes<HTMLButtonElement> & { variant?: "primary" | "secondary" | "ghost" | "danger"; size?: "sm" },
) {
  return <button type={type} className={["btn", variant, size, className].filter(Boolean).join(" ")} {...rest} />;
}

/// Sets the content width for one of the three page types.
export function Page({ kind, children }: { kind: "list" | "detail" | "settings"; children: ReactNode }) {
  return <div className={`pg pg-${kind}`}>{children}</div>;
}

/// The one header every page shares: back link, title, one meta line, actions on the right.
export function PageHeader(
  { title, back, meta, actions, leading }:
  { title: ReactNode; back?: { href: string; label: string }; meta?: ReactNode; actions?: ReactNode; leading?: ReactNode },
) {
  return (
    <header className="page-head">
      {back && <a className="back" href={back.href}>← {back.label}</a>}
      <div className="page-head-row">
        {leading}
        <div className="page-head-text">
          <h1>{title}</h1>
          {meta && <div className="meta">{meta}</div>}
        </div>
        {actions && <div className="actions">{actions}</div>}
      </div>
    </header>
  );
}

export function Section({ title, actions, children }: { title: ReactNode; actions?: ReactNode; children: ReactNode }) {
  return (
    <section className="section">
      <div className="section-head">
        <h2>{title}</h2>
        {actions}
      </div>
      {children}
    </section>
  );
}

/// A panel; with `onSubmit` it is the form itself.
export function Card({ title, onSubmit, className, children }: { title?: ReactNode; onSubmit?: (e: FormEvent) => unknown; className?: string; children: ReactNode }) {
  const cls = className ? `card ${className}` : "card";
  const body = <>{title && <h3>{title}</h3>}{children}</>;
  return onSubmit ? <form className={cls} onSubmit={(e) => { e.preventDefault(); onSubmit(e); }}>{body}</form> : <div className={cls}>{body}</div>;
}

export function Rows({ children }: { children: ReactNode }) {
  return <ul className="rows">{children}</ul>;
}

/// A list row: leading avatar or dot, title (a link when it goes somewhere), meta, actions on the right.
export function Row(
  { leading, title, meta, trailing, href, children }:
  { leading?: ReactNode; title: ReactNode; meta?: ReactNode; trailing?: ReactNode; href?: string; children?: ReactNode },
) {
  return (
    <li className={href ? "row-item linked" : "row-item"}>
      {leading}
      <div className="row-text">
        {href ? <a href={href} className="row-title">{title}</a> : <span className="row-title">{title}</span>}
        {meta && <span className="meta">{meta}</span>}
        {children}
      </div>
      {trailing && <div className="row-trail">{trailing}</div>}
    </li>
  );
}

/// A click anywhere on a card opens `url`, except on its own controls or while text is being selected.
export function openOnClick(url: string | null | undefined) {
  if (!url) return undefined;
  return (e: React.MouseEvent) => {
    if ((e.target as Element).closest("a, button, input, select, textarea, label, summary") || getSelection()?.toString()) return;
    location.hash = url;
  };
}

export function Field({ label, hint, children }: { label: ReactNode; hint?: ReactNode; children: ReactNode }) {
  return (
    <label className="field">
      <span>{label}</span>
      {children}
      {hint && <span className="hint">{hint}</span>}
    </label>
  );
}

export function Empty({ title, hint, action }: { title: ReactNode; hint?: ReactNode; action?: ReactNode }) {
  return (
    <div className="empty">
      <p>{title}</p>
      {hint && <p className="hint">{hint}</p>}
      {action}
    </div>
  );
}

/// Floating bar while a form has unsaved changes.
export function SaveBar({ busy, error, onSave, onDiscard }: { busy: boolean; error: string | null; onSave: () => unknown; onDiscard: () => unknown }) {
  return (
    <div className="savebar" role="region" aria-label="Unsaved changes">
      <span>Unsaved changes</span>
      <ErrorLine error={error} />
      <span className="spacer" />
      <Button variant="ghost" onClick={onDiscard} disabled={busy}>Discard</Button>
      <Button variant="primary" onClick={onSave} disabled={busy}>Save</Button>
    </div>
  );
}

export function ErrorLine({ error }: { error: string | null }) {
  return error ? <p className="error" role="alert">{error}</p> : null;
}

/// Runs an action, shows its error, and calls `done` after success.
export function useAction() {
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /// Resolves to whether `fn` succeeded, so a form can keep its input when it did not.
  // Busy until `done` (usually a reload) has finished too, so nothing is sent from stale data.
  const run = async (fn: () => Promise<unknown>, done?: () => unknown): Promise<boolean> => {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
      return false;
    }
    // fn went through: the result is true even if `done` fails, so a form never invites a resend.
    try {
      await done?.();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
    return true;
  };
  return { error, busy, run };
}

/// Today only the time, otherwise date and time without seconds.
export function when(ms: number | null | undefined): string {
  if (!ms) return "";
  const d = new Date(ms);
  const today = d.toDateString() === new Date().toDateString();
  return d.toLocaleString(undefined, today ? { timeStyle: "short" } : { dateStyle: "medium", timeStyle: "short" });
}

export function Badge({ value }: { value: string | null | undefined }) {
  if (!value) return null;
  return <span className={`badge b-${value}`}>{value.replace(/_/g, " ")}</span>;
}

/// Initial in a tile: agents a rounded square, people a circle.
export function Avatar({ name, agent, size = 24 }: { name: string; agent?: boolean; size?: number }) {
  const initial = name.replace(/^@/, "").charAt(0).toUpperCase() || "?";
  return (
    <span className={agent ? "avatar agent" : "avatar"} style={{ width: size, height: size, fontSize: size * 0.45 }} aria-hidden="true">
      {initial}
    </span>
  );
}
