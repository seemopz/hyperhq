import { createContext, useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState, useSyncExternalStore, type ButtonHTMLAttributes, type FormEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { keyText, useHotkeys } from "../hotkeys";
import type { Agent } from "../api";
import { agentState, paint, personColours, type BotState } from "../bot";

/// Links go somewhere, buttons do something: every action is one of these four.
export function Button(
  { variant = "secondary", size, className, type = "button", ...rest }:
  ButtonHTMLAttributes<HTMLButtonElement> & { variant?: "primary" | "secondary" | "ghost" | "danger"; size?: "sm" },
) {
  return <button type={type} className={["btn", variant, size, className].filter(Boolean).join(" ")} {...rest} />;
}

/// The page's column of panes (views not yet laid out on the pane grid stack their panes).
export function Page({ children }: { kind?: "list" | "detail" | "settings"; children: ReactNode }) {
  return <div className="page-stack">{children}</div>;
}

/// The one header every page shares: back link (also on esc), title, one meta line, actions on the right.
export function PageHeader(
  { title, back, meta, actions, leading }:
  { title: ReactNode; back?: { href: string; label: string }; meta?: ReactNode; actions?: ReactNode; leading?: ReactNode },
) {
  useHotkeys(back ? [{ key: "esc", text: back.label, run: () => (location.hash = back.href), status: true }] : []);
  return (
    <header className="page-head">
      {back && <a className="back" href={back.href}><Key k="esc" /> ← {back.label}</a>}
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

/// A framed pane: fieldset + legend. The legend is the pane's heading (h1 for the page's main pane).
/// With `onSubmit` it is a form. `name` lets hotkeys bind to it (Hotkey.pane). Focus lights the frame (CSS :focus-within);
/// tabIndex -1 makes a click on its text focus it, so the pane stays lit without a focusable child.
export function Pane(
  { title, h1, name, className, onSubmit, aside, children }:
  { title?: ReactNode; h1?: boolean; name?: string; className?: string; onSubmit?: (e: FormEvent) => unknown; aside?: ReactNode; children: ReactNode },
) {
  const set = (
    <fieldset className={className ? `pane ${className}` : "pane"} data-pane={name} tabIndex={-1}>
      {title != null && <legend>{h1 ? <h1>{title}</h1> : <h2>{title}</h2>}{aside != null && <span className="legend-r">{aside}</span>}</legend>}
      {children}
    </fieldset>
  );
  return onSubmit ? <form className="pane-form" onSubmit={(e) => { e.preventDefault(); onSubmit(e); }}>{set}</form> : set;
}

export function Section({ title, actions, children }: { title: ReactNode; actions?: ReactNode; children: ReactNode }) {
  return (
    <Pane title={title} className="full">
      {actions && <div className="tools"><span className="spacer" />{actions}</div>}
      {children}
    </Pane>
  );
}

/// A panel; with `onSubmit` it is the form itself.
export function Card({ title, onSubmit, className, children }: { title?: ReactNode; onSubmit?: (e: FormEvent) => unknown; className?: string; children: ReactNode }) {
  return <Pane title={title} onSubmit={onSubmit} className={className}>{children}</Pane>;
}

/// key ····· value; the value may be a control.
export function Leader({ label, children }: { label: ReactNode; children: ReactNode }) {
  return (
    <div className="leader">
      <span className="muted">{label}</span>
      <span className="dots" aria-hidden="true" />
      <span className="lv">{children}</span>
    </div>
  );
}

// The one animation: a shared ticker that runs only while a spinner is mounted, the tab is visible and motion is allowed.
const FRAMES = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏";
let frame = 0;
let ticker: ReturnType<typeof setInterval> | undefined;
const spinSubs = new Set<() => void>();
function spinSubscribe(f: () => void) {
  spinSubs.add(f);
  ticker ??= setInterval(() => {
    if (document.hidden || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    frame = (frame + 1) % FRAMES.length;
    spinSubs.forEach((s) => s());
  }, 110);
  return () => {
    spinSubs.delete(f);
    if (!spinSubs.size) {
      clearInterval(ticker);
      ticker = undefined;
    }
  };
}

export function Spinner({ className }: { className?: string }) {
  const f = useSyncExternalStore(spinSubscribe, () => frame, () => 0);
  return <span className={className} aria-hidden="true">{FRAMES[f]}</span>;
}

/// A popup in a modal <dialog>: Esc and Cancel call onClose, the focus goes back to where it came from.
/// `drawer` slides it in from the left edge (the menu on narrow screens). A click beside any popup closes it.
export function Modal({ title, onClose, narrow, drawer, children }: { title: ReactNode; onClose: () => void; narrow?: boolean; drawer?: boolean; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  const id = useId();
  useEffect(() => {
    const d = ref.current!;
    const opener = document.activeElement as HTMLElement | null;
    d.showModal();
    return () => {
      d.close();
      opener?.focus?.();
    };
  }, []);
  // A click on the backdrop closes, like Esc; only when it also started there, so selecting text out of a field never closes.
  const downOutside = useRef(false);
  const outside = (e: { target: EventTarget; clientX: number; clientY: number }) => {
    const r = ref.current!.getBoundingClientRect();
    return e.target === ref.current && (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom);
  };
  return createPortal(
    <dialog ref={ref} className={["modal", narrow && "narrow", drawer && "drawer"].filter(Boolean).join(" ")} aria-labelledby={id}
      onCancel={(e) => { e.preventDefault(); onClose(); }}
      onMouseDown={(e) => { downOutside.current = outside(e); }} onClick={(e) => { if (downOutside.current && outside(e)) onClose(); }}>
      <fieldset className="pane">
        <legend><h2 id={id}>{title}</h2></legend>
        {children}
      </fieldset>
    </dialog>,
    document.body,
  );
}

/// What the app frame offers every page: the New task popup (optionally with a project chosen), the company role, the person's departments
/// (`own`: member or lead; `leads`: lead) and a refresh of the signed-in user (after a self-rename).
export const ShellContext = createContext<{ newTask: (project?: string) => void; role: string; own: string[]; leads: string[]; refreshUser: () => void; agents: Agent[]; refreshAgents: () => void }>({ newTask: () => undefined, role: "member", own: [], leads: [], refreshUser: () => undefined, agents: [], refreshAgents: () => undefined });
export const useShell = () => useContext(ShellContext);

type Toast = (text: string, undo?: () => void) => void;
const ToastContext = createContext<Toast>(() => undefined);
/// toast(text) after an action; with `undo` the notice offers [u] Undo for six seconds.
export const useToast = () => useContext(ToastContext);

export function ToastHost({ children }: { children: ReactNode }) {
  const [t, setT] = useState<{ text: string; undo?: () => void } | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const toast = useCallback<Toast>((text, undo) => {
    setT({ text, undo });
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setT(null), undo ? 6000 : 2600);
  }, []);
  const undo = t?.undo && (() => {
    setT(null);
    t.undo!();
  });
  useHotkeys(undo ? [{ key: "u", text: "undo", run: undo }] : [], "global");
  // Hypi sits on the same corner: it moves up by this much while a toast shows.
  const box = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    document.documentElement.style.setProperty("--toast-h", t && box.current ? `${box.current.offsetHeight + 8}px` : "0px");
  }, [t]);
  return (
    <ToastContext.Provider value={toast}>
      {children}
      <div className="toast" role="status" ref={box}>{t && <><span>{t.text}</span>{undo && <Button onClick={undo}>[u] Undo</Button>}</>}</div>
    </ToastContext.Provider>
  );
}

const PHONE = "(max-width: 720px)";
/// Below this width the nav column folds into a drawer behind the menu button (styles.css uses the same breakpoint).
export const NARROW = "(max-width: 1023px)";
/// True while the media query matches, for views that switch layout there, not only style.
export function useMedia(query: string) {
  return useSyncExternalStore(
    (f) => {
      const m = matchMedia(query);
      m.addEventListener("change", f);
      return () => m.removeEventListener("change", f);
    },
    () => matchMedia(query).matches,
    () => false,
  );
}
/// True on phone widths (the CSS breakpoint).
export const usePhone = () => useMedia(PHONE);

// Drafts live outside React, so a remount (poll, route change, a popup closed and opened) keeps what was typed. Until reload.
const drafts = new Map<string, string>();
/// Whether text is typed under `key` right now, wherever it was typed.
export const hasDraft = (key: string) => drafts.has(key);
/// useState for typed text under a stable key; setting "" forgets the draft.
export function useDraft(key: string, initial = "") {
  const [state, setState] = useState(() => ({ key, v: drafts.get(key) ?? initial }));
  const value = state.key === key ? state.v : drafts.get(key) ?? initial;
  const set = useCallback((v: string) => {
    if (v) drafts.set(key, v);
    else drafts.delete(key);
    setState({ key, v });
  }, [key]);
  return [value, set] as const;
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
  // Sky and the spinner mean live: only a running run gets them.
  return <span className={`badge b-${value}`}>{value === "running" && <Spinner />}{value.replace(/_/g, " ")}</span>;
}

/// Agents get their pixel bot (web/src/bot.ts), people their initial in a circle in a colour of their name. `bot` is the agent when
/// the caller has it fresh, else it is looked up by name in the shell's list; `status` is the live
/// status where the caller knows of a run. Without it, the agent's own fields give blocked, paused or idle.
export function Avatar(
  { name, agent, size = 24, bot, status }:
  { name: string; agent?: boolean; size?: number; bot?: Pick<Agent, "avatar" | "role" | "paused" | "blocked">; status?: BotState },
) {
  const { agents } = useShell();
  if (agent) {
    const plain = name.replace(/^@/, "");
    const a = bot ?? agents.find((x) => x.name === plain);
    return <BotAvatar seed={a?.avatar ?? plain} role={a?.role ?? null} state={status ?? (a ? agentState(a, false) : "idle")} size={size} />;
  }
  const plain = name.replace(/^@/, "");
  const initial = plain.charAt(0).toUpperCase() || "?";
  // Nobody ("?", unassigned) keeps the neutral circle.
  const tint = plain && plain !== "?" ? personColours(plain) : null;
  return (
    <span className="avatar" style={{ width: size, height: size, fontSize: size * 0.45, ...tint }} aria-hidden="true">
      {initial}
    </span>
  );
}

// One timer animates every bot on screen; the board and inbox show dozens.
const animated = new Set<(t: number) => void>();
let botTimer: ReturnType<typeof setInterval> | undefined;
function animate(frame: (t: number) => void) {
  animated.add(frame);
  botTimer ??= setInterval(() => {
    const t = performance.now();
    animated.forEach((f) => f(t));
  }, 80);
  return () => {
    animated.delete(frame);
    if (animated.size === 0) {
      clearInterval(botTimer);
      botTimer = undefined;
    }
  };
}

/// Sizes snap to 16, 32 and 64 px so pixels scale by whole numbers; from 32 px it moves (unless the
/// system asks for reduced motion), smaller it stays still.
function BotAvatar({ seed, role, state, size }: { seed: string; role: string | null; state: BotState; size: number }) {
  const px = size <= 24 ? 16 : size < 44 ? 32 : 64;
  const n = px === 64 ? 32 : 16;
  const ref = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;
    paint(canvas, seed, role, state, null);
    if (px < 32 || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    return animate((t) => paint(canvas, seed, role, state, t));
  }, [seed, role, state, px]);
  return <canvas key={n} ref={ref} className="avatar agent bot" width={n} height={n} style={{ width: px, height: px }} aria-hidden="true" />;
}

/// A key label with symbols (↵ ⎋ ⇧); screen readers get the key's name.
export const Key = ({ k }: { k: string }) =>
  keyText(k) === k ? <>{k}</> : <><span aria-hidden="true">{keyText(k)}</span><span className="sr">{k}</span></>;
