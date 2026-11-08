import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, ApiError, co, SESSION_ENDED, type Agent, type Company, type User } from "./api";
import { COMPANY_SECTIONS, href, OPEN_SECTIONS, useRoute, type Route } from "./router";
import { keyText, movePane, useHotkeyHandler, useHotkeyList, useHotkeys, type Hotkey } from "./hotkeys";
import { Inbox } from "./views/Inbox";
import { Board } from "./views/Board";
import { TaskView } from "./views/Task";
import { Agents, AgentView } from "./views/Agents";
import { CompanyView, ConnectorsView, SecretsView } from "./views/Company";
import { Costs } from "./views/Costs";
import { ChatView } from "./views/Chat";
import { Docs, DocView } from "./views/Docs";
import { Notifications, PasswordForm } from "./views/Notifications";
import { NewTask } from "./views/NewTask";
import { Avatar, Button, ErrorLine, Modal, Pane, ShellContext, ToastHost, useToast } from "./views/common";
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
    <ToastHost>
      <Shell key={user.id} user={user} onLogout={() => setUser(null)} />
      {ended && (
        <div className="overlay" role="dialog" aria-modal="true" aria-label="Log in again">
          <Login onLogin={again} note="Your session ended. Log in again to continue; nothing on the page is lost." />
        </div>
      )}
    </ToastHost>
  );
}

// shortcut: a plain framed form; the animated terminal login is its own round.
function Login({ onLogin, note }: { onLogin: (u: User) => void; note?: string }) {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = async () => {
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
      <Pane title={note ? "tty1 · session ended" : "tty1 · hyperhq"} h1 onSubmit={submit}>
        {note && <p className="muted">{note}</p>}
        <label>
          hyperhq login:
          <input type="text" autoComplete="username" autoCapitalize="none" spellCheck={false} value={email} onChange={(e) => setEmail(e.target.value)} required autoFocus />
        </label>
        <label>
          Password:
          <input type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} required />
        </label>
        <ErrorLine error={error} />
        <Button variant="primary" type="submit" disabled={busy}>Log in</Button>
      </Pane>
    </main>
  );
}

// Keys 1-8 go to these; 8 is the company's first section. Board and docs can be switched off per company (spec §4).
const NAV = [
  ["1", "inbox", "Inbox"],
  ["2", "board", "Board"],
  ["3", "agents", "Agents"],
  ["4", "docs", "Docs"],
  ["5", "costs", "Costs"],
  ["6", "connectors", "Connectors"],
  ["7", "secrets", "Secrets"],
] as const;
type NavView = (typeof NAV)[number][1];

interface Usage { key: string | null; tokens: number; runs: number }
interface Budget { scope: string; monthly_tokens: number; used: number }
interface Report { total: Usage[]; agents: Usage[]; budgets: Budget[] }

function thisMonth(): string {
  const d = new Date();
  return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
}

/// The path in the prompt: ~/<company>/<section>[/<id>].
function shellPath(route: Route): string {
  if (route.view === "me") return "~/notifications";
  if (!("slug" in route)) return "~";
  const base = `~/${route.slug}`;
  // shortcut: ids are UUIDs, so the prompt shows their first 8 characters; titles would need one more request per page.
  const id = "id" in route ? route.id.slice(0, 8) : "";
  switch (route.view) {
    case "task": return `${base}/board/${id}`;
    case "agent": return `${base}/agents/${id}`;
    case "chat": return `${base}/agents/chat/${id}`;
    case "doc": return `${base}/docs/${id}`;
    case "company": return `${base}/company/${route.section}`;
    default: return `${base}/${route.view}`;
  }
}

function Shell({ user, onLogout }: { user: User; onLogout: () => void }) {
  const route = useRoute();
  const toast = useToast();
  const [companies, setCompanies] = useState<Company[] | null>(null);
  useEffect(() => {
    api<Company[]>("GET", "/api/companies").then(setCompanies).catch(() => setCompanies([]));
  }, []);
  useEffect(() => {
    if (route.view === "home" && companies && companies.length > 0) location.hash = href({ view: "inbox", slug: companies[0].slug });
  }, [route, companies]);
  // A new page starts at its top with the focus on its content (not on the first render: the page has nothing to announce yet).
  const mainRef = useRef<HTMLElement>(null);
  const first = useRef(true);
  useEffect(() => {
    window.scrollTo(0, 0);
    if (first.current) first.current = false;
    else mainRef.current?.focus({ preventScroll: true });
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
  const role = companies?.find((c) => c.slug === slug)?.role ?? "member";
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
  const isOff = (view: string) => (view === "board" && off.has("board")) || (view === "docs" && off.has("documents"));
  // Count for the nav: what waits for a person in this company.
  const waiting = usePoll(async () => (slug ? ((await co(slug)("GET", "/inbox")) as unknown[]).length : 0), 15_000, [slug]).data ?? 0;
  const agents = usePoll(async () => (slug ? ((await co(slug)("GET", "/agents")) as Agent[]) : []), 30_000, [slug]).data ?? [];
  const usage = usePoll(async () => (slug ? ((await co(slug)("GET", `/usage?month=${thisMonth()}`)) as Report) : null), 60_000, [slug]).data;

  const [popup, setPopup] = useState<null | "help" | "settings" | "logout" | { newTask: string }>(null);
  const close = () => setPopup(null);
  const newTask = (project?: string) => {
    if (!slug) return toast("You are not a member of any company yet.");
    if (role === "viewer") return toast("Viewers can read only.");
    setPopup({ newTask: project ?? "" });
  };
  const go = (r: Route) => (location.hash = href(r));
  useHotkeyHandler();
  useHotkeys([
    { key: "1-8", text: "go to a section", run: (k) => {
      if (!slug) return toast("You are not a member of any company yet.");
      if (k === "8") return go({ view: "company", slug, section: "mission" });
      const [, view, text] = NAV[+k - 1];
      if (isOff(view)) return toast(`${text} is turned off in the company settings.`);
      go({ view, slug });
    } },
    { key: "0", text: "notifications", run: () => go({ view: "me" }) },
    { key: "q", text: "log out", run: () => setPopup("logout") },
    { key: "[/]", text: "pane", run: (k) => movePane(k === "]" ? 1 : -1), status: true },
    { key: "?", text: "help", run: () => setPopup("help"), status: true },
  ], "global");

  // Status line and shell heights for the sticky nav column, composers and the toast.
  const shellRef = useRef<HTMLElement>(null);
  const statusRef = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const ro = new ResizeObserver(() => {
      const root = document.documentElement.style;
      if (shellRef.current) root.setProperty("--shell-h", `${shellRef.current.offsetHeight}px`);
      if (statusRef.current) root.setProperty("--status-h", `${statusRef.current.offsetHeight}px`);
    });
    if (shellRef.current) ro.observe(shellRef.current);
    if (statusRef.current) ro.observe(statusRef.current);
    return () => ro.disconnect();
  }, []);

  const current: string =
    route.view === "task" ? "board" : route.view === "agent" || route.view === "chat" ? "agents" : route.view === "doc" ? "docs" : route.view;
  const section = route.view === "company" ? route.section : null;
  const sections = COMPANY_SECTIONS.filter(([id]) => role === "admin" || OPEN_SECTIONS.includes(id));
  const runs = new Map(usage?.agents.map((u) => [u.key, u.runs]));
  return (
    <ShellContext.Provider value={{ newTask, role }}>
      <div className="app" id="app">
        <a className="skip" href="#main" onClick={(e) => { e.preventDefault(); mainRef.current?.focus(); }}>Skip to content</a>
        <header className="shell" ref={shellRef}>
          <span className="prompt">
            <span className="user">{user.name}@hyperhq</span>:<span className="path">{shellPath(route)}</span>$ <span className="cursor" aria-hidden="true">_</span>
          </span>
          {slug && <TeamBar slug={slug} agents={agents} runs={runs} />}
        </header>
        <div className="body">
          <div className="navcol">
            {slug && (
              <Button variant="primary" onClick={() => newTask()} disabled={role === "viewer"} title={role === "viewer" ? "Viewers can read only." : undefined}>
                + New task
              </Button>
            )}
            {slug && (
              <Pane className="nav" title={companies && companies.length > 1 ? (
                <select aria-label="Company" value={slug} onChange={(e) => go({ view: "inbox", slug: e.target.value })}>
                  {companies.map((c) => <option key={c.slug} value={c.slug}>{c.slug}</option>)}
                </select>
              ) : slug}>
                <nav className="links" aria-label="Main">
                  {NAV.filter(([, view]) => !isOff(view)).map(([k, view, text]) => (
                    <a key={view} href={href({ view: view as NavView, slug })} aria-current={current === view ? "page" : undefined} aria-keyshortcuts={k}>
                      <span className="k" aria-hidden="true">{k}</span>{text}
                      {view === "inbox" && waiting > 0 && <span className="n" aria-label={`${waiting} waiting`}>{waiting}</span>}
                    </a>
                  ))}
                </nav>
              </Pane>
            )}
            {slug && (
              <Pane className="nav navco" title="company">
                <nav className="links" aria-label="Company">
                  {sections.map(([id, text]) => (
                    <a key={id} href={href({ view: "company", slug, section: id })} aria-current={section === id ? "page" : undefined} aria-keyshortcuts={id === "mission" ? "8" : undefined}>
                      <span className="k" aria-hidden="true">{id === "mission" ? "8" : " "}</span>{text}
                    </a>
                  ))}
                </nav>
              </Pane>
            )}
            <Pane className="nav navfoot" title="account">
              <a href={href({ view: "me" })} aria-current={route.view === "me" ? "page" : undefined} aria-keyshortcuts="0">
                <span className="k" aria-hidden="true">0</span>Notifications
              </a>
              <button type="button" className="navbtn" onClick={() => setPopup("settings")}><span className="k" aria-hidden="true"> </span>Settings</button>
              <button type="button" className="navbtn" onClick={() => setPopup("logout")} aria-keyshortcuts="q"><span className="k" aria-hidden="true">q</span>Log out</button>
            </Pane>
          </div>
          {/* Keyed by company and item: switching never carries a draft over to the next one. */}
          <main className="main" id="main" tabIndex={-1} ref={mainRef}>
            {companies && companies.length === 0 && route.view !== "me" && (
              <Pane title="no company" h1 className="full">
                <div className="empty"><p>You are not a member of any company yet.</p><p className="muted">An admin can add you. Your notifications stay under 0.</p></div>
              </Pane>
            )}
            {"slug" in route && isOff(current) ? (
              <Pane title={current} className="full">
                <div className="empty"><h1>{current === "docs" ? "Docs are" : "The board is"} turned off</h1><p className="muted">An admin can turn it on again under Company → Settings.</p></div>
              </Pane>
            ) : (
              <>
                {route.view === "me" && <Notifications />}
                {route.view === "inbox" && <Inbox key={route.slug} slug={route.slug} />}
                {route.view === "board" && <Board key={route.slug} slug={route.slug} />}
                {route.view === "task" && <TaskView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
                {route.view === "agents" && <Agents key={route.slug} slug={route.slug} />}
                {route.view === "agent" && <AgentView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
                {route.view === "company" && <CompanyView key={route.slug} slug={route.slug} section={route.section} />}
                {route.view === "costs" && <Costs key={route.slug} slug={route.slug} />}
                {route.view === "connectors" && <ConnectorsView key={route.slug} slug={route.slug} />}
                {route.view === "secrets" && <SecretsView key={route.slug} slug={route.slug} />}
                {route.view === "chat" && <ChatView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
                {route.view === "docs" && <Docs key={route.slug} slug={route.slug} />}
                {route.view === "doc" && <DocView key={`${route.slug}/${route.id}`} slug={route.slug} id={route.id} />}
              </>
            )}
          </main>
        </div>
        <StatusLine ref={statusRef} live={slug ? liveText(agents.length, usage) : ""} onHelp={() => setPopup("help")} />
      </div>
      {popup === "help" && <Help close={close} />}
      {popup === "settings" && (
        <Modal title="settings" onClose={close}>
          <h3>Appearance</h3>
          <label>Design
            <select disabled aria-describedby="set-theme-h"><option>dark</option></select>
            <span className="hint" id="set-theme-h">Dark is the only design for now. Other designs will be picked here.</span>
          </label>
          <h3>Account</h3>
          <p>Signed in as <span className="vio">{user.email}</span>.</p>
          <details className="more"><summary>Change password</summary><PasswordForm /></details>
          <div><Button variant="primary" onClick={close}>Close</Button></div>
        </Modal>
      )}
      {popup === "logout" && (
        <Modal title="log out" onClose={close} narrow>
          <p>Log out of HyperHQ? You come back to the login.</p>
          <div className="row wrap">
            <Button variant="primary" onClick={logout} autoFocus>Log out</Button>
            <Button onClick={close}>Cancel</Button>
          </div>
        </Modal>
      )}
      {popup && typeof popup === "object" && slug && <NewTask slug={slug} project={popup.newTask} close={close} />}
    </ShellContext.Provider>
  );
}

/// Month values as /usage and the budgets know them; there is no daily or dollar budget.
// shortcut: no live status source yet (running runs, working agents), so the segment shows no spinner and no running count.
function liveText(agents: number, usage: Report | null | undefined): string {
  const co = usage?.budgets.find((b) => b.scope === "company");
  const total = usage?.total[0];
  const month = co && co.monthly_tokens > 0
    ? `${Math.round((co.used / co.monthly_tokens) * 100)} % of the token budget`
    : `${((total?.tokens ?? 0) / 1e6).toFixed(1)}M tokens`;
  return `○ ${agents} agents · ${month} this month`;
}

/// One row: the agents by activity (runs this month, paused ones last); those that do not fit go under +N.
function TeamBar({ slug, agents, runs }: { slug: string; agents: Agent[]; runs: Map<string | null, number> }) {
  const list = agents.slice().sort((a, b) => Number(a.paused) - Number(b.paused) || (runs.get(b.id) ?? 0) - (runs.get(a.id) ?? 0));
  const ref = useRef<HTMLElement>(null);
  // null: measure with everyone shown, then keep as many as fit next to the +N button.
  const [fit, setFit] = useState<number | null>(null);
  const ids = list.map((a) => a.id).join();
  useLayoutEffect(() => setFit(null), [ids]);
  useEffect(() => {
    const ro = new ResizeObserver(() => setFit(null));
    if (ref.current) ro.observe(ref.current);
    return () => ro.disconnect();
  }, []);
  useLayoutEffect(() => {
    const box = ref.current;
    if (fit !== null || !box) return;
    const gap = 14, more = 48;
    const widths = [...box.querySelectorAll<HTMLElement>(":scope > a")].map((a) => a.offsetWidth);
    const room = box.clientWidth;
    const all = widths.reduce((s, w) => s + w, 0) + gap * Math.max(0, widths.length - 1);
    if (all <= room) return setFit(widths.length);
    let used = more, n = 0;
    while (n < widths.length && used + widths[n] + gap <= room) used += widths[n++] + gap;
    setFit(n);
  }, [fit, ids]);
  const shown = fit ?? list.length;
  const glyph = (a: Agent) => <span className="muted" aria-hidden="true">{a.paused ? "‖" : "○"}</span>;
  const link = (a: Agent) => (
    <a key={a.id} href={href({ view: "agent", slug, id: a.id })} aria-label={a.paused ? `${a.name}, paused` : a.name}>
      <Avatar name={a.name} agent size={14} /><span className="name" aria-hidden="true">{a.name}</span>{glyph(a)}
    </a>
  );
  return (
    <nav className="team" aria-label="Team" ref={ref}>
      {list.slice(0, shown).map((a) => link(a))}
      {shown < list.length && (
        <details className="tmore" onKeyDown={(e) => { if (e.key === "Escape") e.currentTarget.open = false; }}>
          <summary aria-label={`${list.length - shown} more agents`}>+{list.length - shown}</summary>
          <div className="tdrop">{list.slice(shown).map((a) => link(a))}</div>
        </details>
      )}
    </nav>
  );
}

function StatusLine({ ref, live, onHelp }: { ref: React.Ref<HTMLElement>; live: string; onHelp: () => void }) {
  const keys = useHotkeyList();
  const shown = [...keys.page, ...keys.global].filter((k) => k.status);
  return (
    <footer className="status" ref={ref}>
      {shown.map((k) => k.key === "?" ? (
        <button key="?" type="button" className="key" onClick={onHelp} aria-keyshortcuts="?"><b>?</b><span>{k.text}</span></button>
      ) : (
        <span key={k.key} className="key"><b>{keyText(k.key)}</b><span>{k.text}</span></span>
      ))}
      <span className="live">{live}</span>
    </footer>
  );
}

// Backend gaps the design waits for; listed in the help so nobody looks for them in vain.
const NOT_YET = [
  "Live status of agents and running runs: no data source yet, so the team bar shows only paused agents.",
  "Run logs stream: they are polled once a second.",
  "Tokens and cost per run: the run API has them only in the monthly usage.",
  "Sender of inbox items: inbox entries carry no agent id.",
  "Task titles by the agent: a new task takes the first words of its description.",
  "Avatars: agents and people have no avatar field.",
];

function Help({ close }: { close: () => void }) {
  const keys = useHotkeyList();
  const rows = (list: Pick<Hotkey, "key" | "text">[]) => list.map((k) => <tr key={k.key}><td>{keyText(k.key)}</td><td>{k.text}</td></tr>);
  return (
    <Modal title="keys" onClose={close} narrow>
      <div className="stack help">
        {keys.page.length > 0 && <><h3>On this page</h3><table><tbody>{rows(keys.page)}</tbody></table></>}
        <h3>Everywhere</h3>
        <table><tbody>{rows([...keys.global, { key: "tab", text: "next control" }, { key: "enter", text: "activate the focused control" }, { key: "esc", text: "leave a field, close this help" }])}</tbody></table>
        <details className="more"><summary>Not yet available</summary><ul className="steps">{NOT_YET.map((t) => <li key={t} className="muted">{t}</li>)}</ul></details>
        <div><Button variant="primary" onClick={close} autoFocus>Close</Button></div>
      </div>
    </Modal>
  );
}
