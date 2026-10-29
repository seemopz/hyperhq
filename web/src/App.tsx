import { useEffect, useState } from "react";
import { api, ApiError, co, SESSION_ENDED, type Company, type User } from "./api";
import { href, useRoute } from "./router";
import { Inbox } from "./views/Inbox";
import { Board } from "./views/Board";
import { TaskView } from "./views/Task";
import { Agents, AgentView } from "./views/Agents";
import { CompanyView, ConnectorsView, SecretsView } from "./views/Company";
import { Costs } from "./views/Costs";
import { ChatView } from "./views/Chat";
import { Docs, DocView } from "./views/Docs";
import { Notifications } from "./views/Notifications";
import { Avatar, Button } from "./views/common";
import { usePoll } from "./poll";

export function App() {
  const [user, setUser] = useState<User | null | undefined>(undefined);
  const [ended, setEnded] = useState(false);
  useEffect(() => {
    api<{ user: User }>("GET", "/auth/me")
      .then((r) => setUser(r.user))
      .catch(() => setUser(null));
    const end = () => setEnded(true);
    window.addEventListener(SESSION_ENDED, end);
    return () => window.removeEventListener(SESSION_ENDED, end);
  }, []);
  if (user === undefined) return <p className="center hint">Loading…</p>;
  if (user === null) {
    return <Login onLogin={(u) => { setEnded(false); setUser(u); }} />;
  }
  // The login goes over the page, which stays mounted: whatever was being typed survives.
  const again = (u: User) => {
    setEnded(false);
    if (u.id !== user.id) setUser(u);
  };
  return (
    <>
      <Shell key={user.id} user={user} onLogout={() => setUser(null)} />
      {ended && (
        <div className="overlay" role="dialog" aria-modal="true" aria-label="Log in again">
          <Login onLogin={again} note="Your session ended. Log in again to continue; nothing on the page is lost." />
        </div>
      )}
    </>
  );
}

function Login({ onLogin, note }: { onLogin: (u: User) => void; note?: string }) {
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
      <form onSubmit={submit}>
        <span className="mark" aria-hidden="true" />
        <h1>HyperHQ</h1>
        {note && <p className="hint">{note}</p>}
        <label>
          E-mail or user name
          <input type="text" autoComplete="username" autoCapitalize="none" spellCheck={false} value={email} onChange={(e) => setEmail(e.target.value)} required autoFocus />
        </label>
        <label>
          Password
          <input type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} required />
        </label>
        {error && <p className="error" role="alert">{error}</p>}
        <Button variant="primary" type="submit" disabled={busy}>Log in</Button>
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
  // A new page starts at its top; hash changes keep the old scroll position otherwise.
  useEffect(() => {
    window.scrollTo(0, 0);
  }, [route]);
  const logout = async () => {
    await api("POST", "/auth/logout").catch(() => undefined);
    onLogout();
  };
  // Pages outside a company (your notifications) keep the last company's navigation.
  const [last, setLast] = useState<string | null>(null);
  const routeSlug = "slug" in route ? route.slug : null;
  useEffect(() => {
    if (routeSlug) setLast(routeSlug);
  }, [routeSlug]);
  const slug = routeSlug ?? last ?? companies?.[0]?.slug ?? null;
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
        ["connectors", "Connectors"],
        ["secrets", "Secrets"],
        ["company", "Company"],
      ] as const).filter(([view]) => !(view === "board" && off.has("board")) && !(view === "docs" && off.has("documents")))
    : [];
  // Count for the nav: what waits for a person in this company.
  const waiting = usePoll(async () => (slug ? ((await co(slug)("GET", "/inbox")) as unknown[]).length : 0), 15_000, [slug]).data ?? 0;
  const current =
    route.view === "task" ? "board" : route.view === "agent" || route.view === "chat" ? "agents" : route.view === "doc" ? "docs" : route.view;
  return (
    <div className="app">
      <aside className="side">
        <div className="side-inner">
          <a className="brand" href={slug ? href({ view: "inbox", slug }) : "#"}>
            <span className="mark" aria-hidden="true" />
            HyperHQ
          </a>
          {companies && companies.length > 1 && slug && (
            <select aria-label="Company" value={slug} onChange={(e) => (location.hash = href({ view: "inbox", slug: e.target.value }))}>
              {companies.map((c) => (
                <option key={c.slug} value={c.slug}>{c.slug}</option>
              ))}
            </select>
          )}
          {companies && companies.length === 1 && (
            <span className="company"><Avatar name={companies[0].slug} size={20} /> {companies[0].slug}</span>
          )}
          <nav className="nav" aria-label="Sections">
            {nav.map(([view, text]) => (
              <a key={view} href={href({ view, slug: slug! })} aria-current={current === view ? "page" : undefined}>
                <Icon name={view} />
                <span className="nav-label">{text}</span>
                {view === "inbox" && waiting > 0 && <span className="count" aria-label={`${waiting} waiting`}>{waiting}</span>}
              </a>
            ))}
          </nav>
          <div className="side-foot">
            <a className="who" href={href({ view: "me" })} aria-current={route.view === "me" ? "page" : undefined} title={user.name}>
              <Avatar name={user.name} size={22} />
              <span>{user.name}</span>
            </a>
            <Button variant="ghost" size="sm" onClick={logout}>Log out</Button>
          </div>
        </div>
      </aside>
      {/* Keyed by company and item: switching never carries a draft over to the next one. */}
      <main className="page">
        {companies && companies.length === 0 && <p className="hint">You are not a member of any company yet. An admin can add you.</p>}
        {route.view === "me" && <Notifications />}
        {route.view === "inbox" && <Inbox key={route.slug} slug={route.slug} />}
        {route.view === "board" && <Board key={route.slug} slug={route.slug} />}
        {route.view === "task" && <TaskView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
        {route.view === "agents" && <Agents key={route.slug} slug={route.slug} />}
        {route.view === "agent" && <AgentView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
        {route.view === "company" && <CompanyView key={route.slug} slug={route.slug} />}
        {route.view === "costs" && <Costs key={route.slug} slug={route.slug} />}
        {route.view === "connectors" && <ConnectorsView key={route.slug} slug={route.slug} />}
        {route.view === "secrets" && <SecretsView key={route.slug} slug={route.slug} />}
        {route.view === "chat" && <ChatView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
        {route.view === "docs" && <Docs key={route.slug} slug={route.slug} />}
        {route.view === "doc" && <DocView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
      </main>
    </div>
  );
}

// 18px line glyphs, 1.5 stroke, one per nav entry.
const ICONS: Record<string, string> = {
  inbox: "M3 12h5l1.5 3h5L16 12h5M5.5 5h13L21 12v6a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-6z",
  board: "M4 4h4v16H4zM10 4h4v10h-4zM16 4h4v13h-4z",
  agents: "M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8zM18.5 15.5l.8 2.2 2.2.8-2.2.8-.8 2.2-.8-2.2-2.2-.8 2.2-.8z",
  docs: "M7 3h7l5 5v12a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM14 3v5h5M9 13h6M9 17h6",
  costs: "M4 20V10M10 20V4M16 20v-7M22 20H2",
  connectors: "M9 3v5M15 3v5M6 8h12v3a6 6 0 0 1-12 0zM12 17v4",
  secrets: "M6 11h12v10H6zM8 11V7a4 4 0 0 1 8 0v4M12 15v2",
  company: "M4 21V5a1 1 0 0 1 1-1h9a1 1 0 0 1 1 1v16M15 9h4a1 1 0 0 1 1 1v11M2 21h20M8 8h3M8 12h3M8 16h3",
  me: "M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4 21a8 8 0 0 1 16 0",
};

function Icon({ name }: { name: string }) {
  return (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d={ICONS[name]} />
    </svg>
  );
}
