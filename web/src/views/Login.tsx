import { useEffect, useId, useRef, useState, type FormEvent, type MouseEvent, type ReactNode } from "react";
import { api, ApiError, co, type User } from "../api";
import { parse } from "../router";
import { Button, ErrorLine, Spinner } from "./common";
import "./Login.css";

/// The boot lines: before the login nothing about companies, agents or connectors may show (and the front has no version to name).
/// `sandbox` is what the public /health reports for the worker: "bwrap" is on, anything else off; unknown prints no sandbox line.
export function bootLines(sandbox?: string): { text: string; warn?: boolean }[] {
  return [
    { text: "Started hyperhq-server" },
    { text: "Opened the database" },
    ...(sandbox === "bwrap" ? [{ text: "Started the sandbox for agent runs" }] : sandbox ? [{ text: "Sandbox is off (dev)", warn: true }] : []),
    { text: "Reached target login" },
  ];
}
const LOGO = [
  "██╗  ██╗██╗   ██╗██████╗ ███████╗██████╗ ██╗  ██╗ ██████╗ ",
  "██║  ██║╚██╗ ██╔╝██╔══██╗██╔════╝██╔══██╗██║  ██║██╔═══██╗",
  "███████║ ╚████╔╝ ██████╔╝█████╗  ██████╔╝███████║██║   ██║",
  "██╔══██║  ╚██╔╝  ██╔═══╝ ██╔══╝  ██╔══██╗██╔══██║██║▄▄ ██║",
  "██║  ██║   ██║   ██║     ███████╗██║  ██║██║  ██║╚██████╔╝",
  "╚═╝  ╚═╝   ╚═╝   ╚═╝     ╚══════╝╚═╝  ╚═╝╚═╝  ╚═╝ ╚══▀▀═╝ ",
];

/// What a failed login prints: the tty's "Login incorrect" for wrong credentials, the server's reason otherwise.
export function loginError(err: unknown): string {
  if (err instanceof ApiError) return err.status === 401 ? "Login incorrect" : err.message;
  return "The server cannot be reached. Try again.";
}

/// The command the terminal types after a login: the app stays on the page in the address bar.
export function openCommand(hash: string): string {
  const r = parse(hash);
  const target = r.view === "me" ? "notifications" : "id" in r ? `${r.view} ${r.id.slice(0, 8)}` : r.view;
  return `hyperhq open ${target}`;
}

interface Usage { budgets: { scope: string; monthly_tokens: number; used: number }[] }

/// The summary after a login, from real data only: what waits in the inbox and the company's token budget.
export function summaryLines(inbox: number, usage: Usage | null): string[] {
  const co = usage?.budgets.find((b) => b.scope === "company");
  return [
    inbox === 1 ? "1 item waits in your inbox" : `${inbox} items wait in your inbox`,
    co && co.monthly_tokens > 0 ? `${Math.round((co.used / co.monthly_tokens) * 100)} % of this month's token budget used` : "No company token budget set",
  ];
}

async function summary(): Promise<string[]> {
  const d = new Date();
  const month = `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
  const [inbox, usage] = await Promise.all([
    co("GET", "/inbox") as Promise<unknown[]>,
    (co("GET", `/usage?month=${month}`) as Promise<Usage>).catch(() => null),
  ]);
  return summaryLines(inbox.length, usage);
}

const reduced = () => typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;

/// The login: the animated terminal on a fresh start; with `note` (the session ended) a plain popup over the page.
export function Login({ onLogin, note }: { onLogin: (u: User) => void; note?: string }) {
  return note ? <Relogin onLogin={onLogin} note={note} /> : <Terminal onLogin={onLogin} />;
}

interface Line { id: number; text: ReactNode; cls?: string; spin?: boolean }

/// Timed steps that a key or tap skips. Each sequence starts at normal speed (instant with reduced motion);
/// a newer sequence or an unmount cancels the older one: its waits resolve false.
function useSequence() {
  const s = useRef({ gen: 0, fast: false, skipped: false, wake: null as null | (() => void) }).current;
  useEffect(() => () => {
    s.gen++;
    s.wake?.();
  }, [s]);
  const start = () => {
    const gen = ++s.gen;
    s.fast = reduced();
    s.skipped = false;
    /// Waits `ms` (at once when fast, unless `always`); false when the sequence was cancelled meanwhile.
    return (ms: number, always = false) => new Promise<boolean>((res) => {
      if (s.gen !== gen) return res(false);
      if ((s.fast && !always) || ms <= 0) return res(true);
      const t = setTimeout(() => s.wake?.(), ms);
      s.wake = () => {
        clearTimeout(t);
        s.wake = null;
        res(s.gen === gen);
      };
    });
  };
  const skip = () => {
    s.fast = s.skipped = true;
    s.wake?.();
  };
  return { start, skip, state: s };
}

function Terminal({ onLogin }: { onLogin: (u: User) => void }) {
  const [lines, setLines] = useState<Line[]>([]);
  const [prompt, setPrompt] = useState<"user" | "pass" | null>(null);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [cmd, setCmd] = useState<{ who: string; full: string; typed: string } | null>(null);
  const [busy, setBusy] = useState(true);
  const [leaving, setLeaving] = useState(false);
  const seq = useSequence();
  const nextId = useRef(0);
  const userRef = useRef<HTMLInputElement>(null);
  const passRef = useRef<HTMLInputElement>(null);
  const add = (text: ReactNode, cls?: string, spin?: boolean) => {
    const id = nextId.current++;
    setLines((l) => [...l, { id, text, cls, spin }]);
    return id;
  };

  useEffect(() => {
    const wait = seq.start();
    setLines([]);
    (async () => {
      // /health answers 503 with the same body when degraded (as without a sandbox), so the status is not checked.
      const sandbox = await Promise.race([
        fetch("/health").then((r) => r.json()).then((h) => h?.worker?.sandbox as string | undefined, () => undefined),
        new Promise<undefined>((r) => setTimeout(r, 1000)),
      ]);
      if (!(await wait(0))) return;
      for (const b of bootLines(sandbox)) {
        add(<>{b.warn ? <span className="warn">[ WARN ]</span> : <span className="ok">[  OK  ]</span>} {b.text}</>, "boot");
        if (!(await wait(120))) return;
      }
      add("");
      for (const l of LOGO) {
        add(l, "logo");
        if (!(await wait(55))) return;
      }
      add("");
      add(<>HyperHQ <span className="muted">(tty1)</span> · {new Date().toDateString()}</>);
      add("");
      setBusy(false);
      setPrompt("user");
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // A key or tap while a sequence plays skips the rest of it.
  useEffect(() => {
    if (!busy) return;
    document.addEventListener("keydown", seq.skip);
    document.addEventListener("pointerdown", seq.skip);
    return () => {
      document.removeEventListener("keydown", seq.skip);
      document.removeEventListener("pointerdown", seq.skip);
    };
  }, [busy, seq.skip]);

  useEffect(() => {
    (prompt === "pass" ? passRef : userRef).current?.focus();
  }, [prompt]);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (prompt === "user") {
      if (username.trim()) setPrompt("pass");
      return;
    }
    if (prompt !== "pass") return;
    const wait = seq.start();
    const pw = password;
    setPassword("");
    setPrompt(null);
    setBusy(true);
    add(`hyperhq login: ${username.trim()}`);
    add("Password:");
    const auth = add("Authenticating", undefined, true);
    const [res, alive] = await Promise.all([
      api<{ user: User }>("POST", "/auth/login", { username: username.trim(), password: pw }).then((r) => r.user, (err: unknown) => loginError(err)),
      wait(900),
    ]);
    if (!alive) return;
    // Drops only the spinner: the line itself stays, so a screen reader does not read it again.
    setLines((l) => l.map((x) => (x.id === auth ? { ...x, spin: false } : x)));
    if (typeof res === "string") {
      add(<span className="danger">{res}</span>);
      add("");
      setBusy(false);
      setPrompt("user");
      return;
    }
    const motd = await Promise.race([summary().catch(() => []), new Promise<string[]>((r) => setTimeout(() => r([]), 2000))]);
    add("");
    for (const m of motd) {
      add(<><span className="muted">●</span> {m}</>, "bul");
      if (!(await wait(90))) return;
    }
    if (motd.length) add("");
    const full = openCommand(location.hash);
    for (let i = 1; i <= full.length; i++) {
      setCmd({ who: `${res.username}@hyperhq`, full, typed: full.slice(0, i) });
      if (!(await wait(45))) return;
    }
    // Reduced motion shows the summary at once, so it stays a moment to be read; a skip leaves at once.
    if (!(await wait(seq.state.skipped ? 0 : reduced() ? 1600 : 350, true))) return;
    setLeaving(true);
    if (!(await wait(260))) return;
    onLogin(res);
  };

  // A click anywhere in the terminal keeps typing in the current prompt, like a real tty.
  const keepFocus = (e: MouseEvent) => {
    const input = (prompt === "pass" ? passRef : userRef).current;
    if (input && (e.target as HTMLElement).tagName !== "INPUT") {
      e.preventDefault();
      input.focus();
    }
  };
  const typedDone = cmd !== null && cmd.typed === cmd.full;
  return (
    <main className="tlogin" onMouseDown={keepFocus}>
      <h1 className="sr">Log in to HyperHQ</h1>
      <fieldset className={leaving ? "pane term leaving" : "pane term"}>
        <legend>tty1 · hyperhq</legend>
        <div className="tout" aria-live="polite">
          {lines.map((l) => (
            <div key={l.id} className={l.cls ? `tl ${l.cls}` : "tl"} aria-hidden={l.cls === "logo" || undefined}>
              {l.text}
              {l.spin && <> <Spinner className="sky" /></>}
            </div>
          ))}
          {prompt && (
            <form className="tform" aria-label="Log in" onSubmit={submit} noValidate>
              <div className="tl tline">
                <label htmlFor="tin-user">hyperhq login:<span className="sr"> username</span></label>
                <input
                  id="tin-user" ref={userRef} name="username" autoComplete="username" autoCapitalize="none" spellCheck={false}
                  enterKeyHint="next" placeholder=" " value={username} onChange={(e) => setUsername(e.target.value)} readOnly={prompt === "pass"}
                />
              </div>
              {prompt === "pass" && (
                <div className="tl tline">
                  <label htmlFor="tin-pass">Password:</label>
                  <input
                    id="tin-pass" ref={passRef} name="password" type="password" autoComplete="current-password" className="noecho"
                    enterKeyHint="go" placeholder=" " value={password} onChange={(e) => setPassword(e.target.value)}
                  />
                </div>
              )}
              {/* With two fields Enter submits only when the form has a submit button. */}
              <button type="submit" className="sr">{prompt === "pass" ? "Log in" : "Next"}</button>
            </form>
          )}
          {cmd && (
            <div className="tl">
              {cmd.who}:<span className="vio">~</span>$ {/* typed char by char: hidden from screen readers, announced once complete */}
              <span aria-hidden="true">{cmd.typed}</span>
              <span className="tcur" aria-hidden="true">█</span>
              {typedDone && <span className="sr">{cmd.full}</span>}
            </div>
          )}
        </div>
      </fieldset>
      <p className="muted thint">{busy ? "Any key or tap skips the animation." : " "}</p>
    </main>
  );
}

/// The session ended (a 401): the login goes over the page, which stays as it is. Only logging in again or out ends it.
function Relogin({ onLogin, note }: { onLogin: (u: User) => void; note: string }) {
  const ref = useRef<HTMLDialogElement>(null);
  const passRef = useRef<HTMLInputElement>(null);
  const id = useId();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    const d = ref.current!;
    d.showModal();
    return () => d.close();
  }, []);
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    try {
      const r = await api<{ user: User }>("POST", "/auth/login", { username: username.trim(), password });
      onLogin(r.user);
    } catch (err) {
      setError(loginError(err));
      setPassword("");
      passRef.current?.focus();
    } finally {
      setBusy(false);
    }
  };
  // Someone else at the desk: leave the page for the full login.
  const logout = async () => {
    await api("POST", "/auth/logout").catch(() => undefined);
    location.reload();
  };
  return (
    <dialog ref={ref} className="modal narrow relogin" aria-labelledby={id} onCancel={(e) => e.preventDefault()}>
      <fieldset className="pane">
        <legend>tty1 · session ended</legend>
        <form className="stack" onSubmit={submit} noValidate>
          <h2 id={id}>Log in again</h2>
          <p className="muted">{note}</p>
          <div className="rlgrid">
            <label htmlFor="rl-user">hyperhq login:</label>
            <input id="rl-user" name="username" autoComplete="username" autoCapitalize="none" spellCheck={false} value={username} onChange={(e) => setUsername(e.target.value)} autoFocus />
            <label htmlFor="rl-pass">Password:</label>
            <input
              id="rl-pass" ref={passRef} name="password" type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)}
              aria-invalid={error ? true : undefined} aria-describedby={error ? `${id}-err` : undefined}
            />
          </div>
          <div id={`${id}-err`}><ErrorLine error={error} /></div>
          <div className="row wrap">
            <Button variant="primary" type="submit" disabled={busy}>Log in</Button>
            <Button onClick={logout}>Log out</Button>
          </div>
        </form>
      </fieldset>
    </dialog>
  );
}
