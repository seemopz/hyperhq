import { useEffect, useState } from "react";
import { api, ApiError, co, type Company, type User } from "./api";
import { href, useRoute } from "./router";
import { Inbox } from "./views/Inbox";
import { Board } from "./views/Board";
import { TaskView } from "./views/Task";
import { Agents, AgentView } from "./views/Agents";
import { CompanyView } from "./views/Company";
import { Costs } from "./views/Costs";
import { ChatView } from "./views/Chat";
import { Docs, DocView } from "./views/Docs";
import { Notifications } from "./views/Notifications";

export function App() {
  const [user, setUser] = useState<User | null | undefined>(undefined);
  useEffect(() => {
    api<{ user: User }>("GET", "/auth/me")
      .then((r) => setUser(r.user))
      .catch(() => setUser(null));
  }, []);
  if (user === undefined) return <p className="center muted">Loading…</p>;
  if (user === null) return <Login onLogin={setUser} />;
  return <Shell user={user} onLogout={() => setUser(null)} />;
}

function Login({ onLogin }: { onLogin: (u: User) => void }) {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    try {
      const r = await api<{ user: User }>("POST", "/auth/login", { email, password });
      onLogin(r.user);
    } catch (err) {
      setError(err instanceof ApiError ? err.message : "login failed");
    } finally {
      setBusy(false);
    }
  };
  return (
    <main className="login">
      <form onSubmit={submit} className="card">
        <h1>GuildHQ</h1>
        <label>
          E-mail or user name
          <input type="text" autoComplete="username" autoCapitalize="none" spellCheck={false} value={email} onChange={(e) => setEmail(e.target.value)} required />
        </label>
        <label>
          Password
          <input type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} required />
        </label>
        {error && <p className="error" role="alert">{error}</p>}
        <button type="submit" disabled={busy}>Log in</button>
      </form>
    </main>
  );
}

function Shell({ user, onLogout }: { user: User; onLogout: () => void }) {
  const route = useRoute();
  const [companies, setCompanies] = useState<Company[] | null>(null);
  useEffect(() => {
    api<Company[]>("GET", "/api/companies").then(setCompanies).catch(() => setCompanies([]));
  }, []);
  useEffect(() => {
    if (route.view === "home" && companies && companies.length > 0) location.hash = href({ view: "inbox", slug: companies[0].slug });
  }, [route, companies]);
  const logout = async () => {
    await api("POST", "/auth/logout").catch(() => undefined);
    onLogout();
  };
  const slug = "slug" in route ? route.slug : null;
  // Board and documents can be switched off per company (spec §4).
  const [off, setOff] = useState<Set<string>>(new Set());
  useEffect(() => {
    if (!slug) return;
    let alive = true; // a slow answer for the previous company must not set this one's views
    co(slug)("GET", "/settings")
      .then((s: { company: Record<string, string> }) =>
        alive && setOff(new Set(["board", "documents"].filter((k) => s.company[k] === "off"))))
      .catch(() => alive && setOff(new Set()));
    return () => {
      alive = false;
    };
  }, [slug]);
  const nav = slug
    ? ([
        ["inbox", "Inbox"],
        ["board", "Board"],
        ["agents", "Agents"],
        ["docs", "Docs"],
        ["costs", "Costs"],
        ["company", "Company"],
      ] as const).filter(([view]) => !(view === "board" && off.has("board")) && !(view === "docs" && off.has("documents")))
    : [];
  const current =
    route.view === "task" ? "board" : route.view === "agent" || route.view === "chat" ? "agents" : route.view === "doc" ? "docs" : route.view;
  return (
    <>
      <header className="top">
        <strong className="brand">GuildHQ</strong>
        {companies && companies.length > 1 && slug && (
          <select aria-label="Company" value={slug} onChange={(e) => (location.hash = href({ view: "inbox", slug: e.target.value }))}>
            {companies.map((c) => (
              <option key={c.slug} value={c.slug}>{c.slug}</option>
            ))}
          </select>
        )}
        {companies && companies.length === 1 && <span className="muted">{companies[0].slug}</span>}
        <nav>
          {nav.map(([view, text]) => (
            <a key={view} href={href({ view, slug: slug! })} aria-current={current === view ? "page" : undefined}>{text}</a>
          ))}
        </nav>
        <span className="spacer" />
        <a className="small" href={href({ view: "me" })} aria-current={route.view === "me" ? "page" : undefined}>{user.name}</a>
        <button className="link" onClick={logout}>Log out</button>
      </header>
      {/* Keyed by company and item: switching never carries a draft over to the next one. */}
      <main className="page">
        {companies && companies.length === 0 && <p className="muted">You are not a member of any company yet. An admin can add you.</p>}
        {route.view === "me" && <Notifications />}
        {route.view === "inbox" && <Inbox key={route.slug} slug={route.slug} />}
        {route.view === "board" && <Board key={route.slug} slug={route.slug} />}
        {route.view === "task" && <TaskView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
        {route.view === "agents" && <Agents key={route.slug} slug={route.slug} />}
        {route.view === "agent" && <AgentView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
        {route.view === "company" && <CompanyView key={route.slug} slug={route.slug} />}
        {route.view === "costs" && <Costs key={route.slug} slug={route.slug} />}
        {route.view === "chat" && <ChatView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
        {route.view === "docs" && <Docs key={route.slug} slug={route.slug} />}
        {route.view === "doc" && <DocView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
      </main>
    </>
  );
}
