import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { api, ApiError, type User } from "../api";
import { Button, ErrorLine } from "./common";
import "./Login.css";

/// What a failed login says: one plain line for wrong credentials, the server's reason otherwise.
export function loginError(err: unknown): string {
  if (err instanceof ApiError) return err.status === 401 ? "Wrong username or password." : err.message;
  return "The server cannot be reached. Try again.";
}

/// The two fields and the button; a failed try clears the password and puts the focus back on it.
function LoginForm({ onLogin, id, children }: { onLogin: (u: User) => void; id: string; children?: React.ReactNode }) {
  const passRef = useRef<HTMLInputElement>(null);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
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
  return (
    <form className="stack" onSubmit={submit} noValidate>
      <label>Username
        <input name="username" autoComplete="username" autoCapitalize="none" spellCheck={false} value={username} onChange={(e) => setUsername(e.target.value)} autoFocus />
      </label>
      <label>Password
        <input
          ref={passRef} name="password" type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)}
          aria-invalid={error ? true : undefined} aria-describedby={error ? `${id}-err` : undefined}
        />
      </label>
      <div id={`${id}-err`}><ErrorLine error={error} /></div>
      <div className="row wrap">
        <Button variant="primary" type="submit" disabled={busy}>{busy ? "Logging in…" : "Log in"}</Button>
        {children}
      </div>
    </form>
  );
}

/// The login: a card in the middle of the page; with `note` (the session ended) a popup over the page.
export function Login({ onLogin, note }: { onLogin: (u: User) => void; note?: string }) {
  const id = useId();
  if (note) return <Relogin onLogin={onLogin} note={note} />;
  return (
    <main className="login">
      <section className="pane" aria-labelledby={`${id}-h`}>
        <span className="brand"><span className="logo" aria-hidden="true">H</span>HyperHQ</span>
        <h1 id={`${id}-h`}>Log in</h1>
        <LoginForm onLogin={onLogin} id="li" />
      </section>
      <p className="hint">People and agents, working as one company.</p>
    </main>
  );
}

/// The session ended (a 401): the login goes over the page, which stays as it is. Only logging in again or out ends it.
function Relogin({ onLogin, note }: { onLogin: (u: User) => void; note: string }) {
  const ref = useRef<HTMLDialogElement>(null);
  const id = useId();
  useEffect(() => {
    const d = ref.current!;
    d.showModal();
    return () => d.close();
  }, []);
  // Someone else at the desk: leave the page for the full login.
  const logout = async () => {
    await api("POST", "/auth/logout").catch(() => undefined);
    location.reload();
  };
  return (
    <dialog ref={ref} className="modal narrow relogin" aria-labelledby={id} onCancel={(e) => e.preventDefault()}>
      <header className="modal-h"><h2 id={id}>Log in again</h2></header>
      <div className="modal-b">
        <p className="muted">{note}</p>
        <LoginForm onLogin={onLogin} id="rl"><Button onClick={logout}>Log out</Button></LoginForm>
      </div>
    </dialog>
  );
}
