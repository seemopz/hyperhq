import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, ApiError, co, getLive, SESSION_ENDED, type Agent, type User } from "./api";
import { ADMIN_GROUPS, ADMIN_SECTIONS, adminGroup, groupSections, href, useRoute, type AdminSection, type Route } from "./router";
import { keyText, movePane, useHotkeyHandler, useHotkeyList, useHotkeys, type Hotkey } from "./hotkeys";
import { Inbox } from "./views/Inbox";
import { Board } from "./views/Board";
import { TaskView } from "./views/Task";
import { Agents, AgentView } from "./views/Agents";
import { ClaudeAccess, CompanyView, ConnectorsView, SecretsView, type CompanySection } from "./views/Company";
import { Costs } from "./views/Costs";
import { Departments, DepartmentView } from "./views/Departments";
import { ChatView } from "./views/Chat";
import { Docs, DocView } from "./views/Docs";
import { Notes, NoteView } from "./views/Notes";
import { Notifications, PasswordForm } from "./views/Notifications";
import { openNotices, System } from "./views/System";
import { NewTask } from "./views/NewTask";
import { Login } from "./views/Login";
import { Avatar, Button, Modal, Pane, ShellContext, Spinner, ToastHost, useToast } from "./views/common";
import { NotAllowed, SectionPane } from "./views/company/parts";
import { usePoll } from "./poll";
import { markSeen, resetGuide } from "./guide";
import { Guide } from "./views/Guide";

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
      <Shell key={user.id} user={user} onUser={setUser} onLogout={() => setUser(null)} />
      {ended && (
        <div className="overlay" role="dialog" aria-modal="true" aria-label="Log in again">
          <Login onLogin={again} note="Your session ended. Log in again to continue; nothing on the page is lost." />
        </div>
      )}
    </ToastHost>
  );
}

export type ShellState = "loading" | "ready" | "no-company" | "not-member" | "unreachable";

/// The shell state for the HTTP status of `GET /me` (200 when the caller is a member).
export function shellState(status: number): ShellState {
  return status === 200 ? "ready" : status === 503 ? "no-company" : status === 403 ? "not-member" : "unreachable";
}

type Block = { title: "work" | "team" | "company" | "admin"; items: { key: string; route: Route; text: string }[] };

/// The nav blocks for a role. Keys 1-9 number the items in order (0 is the notifications); admins get the Admin block, whose System opens the audit log for admins who are not the Owner.
export function navBlocks(role: string, owner: boolean): Block[] {
  const blocks: { title: Block["title"]; items: [Route, string][] }[] = [
    { title: "work", items: [[{ view: "inbox" }, "Inbox"], [{ view: "board" }, "Board"], [{ view: "projects" }, "Projects"], [{ view: "docs" }, "Docs"], [{ view: "notes" }, "Notes"]] },
    { title: "team", items: [[{ view: "departments" }, "Departments"], [{ view: "agents" }, "Agents"], [{ view: "people" }, "People"]] },
    { title: "company", items: [[{ view: "mission" }, "Mission & goals"], [{ view: "costs" }, "Costs"]] },
  ];
  if (role === "admin") {
    blocks.push({
      title: "admin",
      items: ADMIN_GROUPS.map(([text, sections]): [Route, string] => [{ view: "admin", section: groupSections(sections, owner)[0] }, text]),
    });
  }
  let n = 0;
  return blocks.map((b) => ({ title: b.title, items: b.items.map(([route, text]) => ({ key: ++n <= 9 ? String(n) : " ", route, text })) }));
}

interface Usage { key: string | null; tokens: number; runs: number }
interface Budget { scope: string; monthly_tokens: number; used: number }
interface Report { total: Usage[]; agents: Usage[]; budgets: Budget[] }

function thisMonth(): string {
  const d = new Date();
  return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
}

/// The path in the prompt: ~/<url path>, ids cut to 8 characters.
function shellPath(route: Route): string {
  // shortcut: ids are UUIDs, so the prompt shows their first 8 characters; titles would need one more request per page.
  return "~/" + href(route).slice(2).split("/").map((p, i, all) => (i === all.length - 1 && "id" in route ? p.slice(0, 8) : p)).join("/");
}

function Shell({ user, onUser, onLogout }: { user: User; onUser: (u: User) => void; onLogout: () => void }) {
  const route = useRoute();
  const toast = useToast();
  const [role, setRole] = useState<string | null>(null);
  const [depts, setDepts] = useState<{ own: string[]; leads: string[] }>({ own: [], leads: [] });
  const [status, setStatus] = useState<ShellState>("loading");
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    setStatus("loading");
    co("GET", "/me")
      .then((r: { role: string; departments: string[]; leads: string[] }) => {
        setRole(r.role);
        setDepts({ own: [...new Set([...r.departments, ...r.leads])], leads: r.leads });
        setStatus("ready");
      })
      .catch((e) => setStatus(shellState(e instanceof ApiError ? e.status : 0)));
  }, [attempt]);
  const ready = status === "ready" && role !== null;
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
  const [off, setOff] = useState<Set<string>>(new Set());
  useEffect(() => {
    if (!ready) return;
    co("GET", "/settings")
      .then((s: { company: Record<string, string> }) => setOff(new Set(["board", "documents"].filter((k) => s.company[k] === "off"))))
      .catch(() => setOff(new Set()));
  }, [ready]);
  const isOff = (view: string) => (view === "board" && off.has("board")) || (view === "docs" && off.has("documents"));
  // Count for the nav: what waits for a person in this company.
  const waiting = usePoll(async () => (ready ? ((await co("GET", "/inbox")) as unknown[]).length : 0), 15_000, [ready]).data ?? 0;
  const agentsPoll = usePoll(async () => (ready ? ((await co("GET", "/agents")) as Agent[]) : []), 30_000, [ready]);
  const agents = agentsPoll.data ?? [];
  // Open notices of the instance (System inbox), for the Owner only.
  const notices = usePoll(async () => (user.instance_admin ? openNotices() : 0), 60_000, [user.instance_admin]).data ?? 0;
  const usage = usePoll(async () => (ready ? ((await co("GET", `/usage?month=${thisMonth()}`)) as Report) : null), 60_000, [ready]).data;
  const live = usePoll(async () => (ready ? getLive() : []), 5_000, [ready]).data ?? [];
  const working = new Set(live.map((r) => r.agent_id));

  const [popup, setPopup] = useState<null | "help" | "settings" | "logout" | { newTask: string }>(null);
  const close = () => setPopup(null);
  const newTask = (project?: string) => {
    if (!ready) return toast("No company yet.");
    if (role !== "admin") markSeen(user.id, "task"); // admins: /tasks says whether a task exists
    setPopup({ newTask: project ?? "" });
  };
  const go = (r: Route) => (location.hash = href(r));
  const blocks = navBlocks(role ?? "member", user.instance_admin);
  useHotkeyHandler();
  useHotkeys([
    { key: "1-9", text: "go to a section", run: (k) => {
      const item = blocks.flatMap((b) => b.items).find((i) => i.key === k);
      if (!item) return;
      if (isOff(item.route.view)) return toast(`${item.text} is turned off in the company settings.`);
      go(item.route);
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

  // The nav item a page belongs to.
  const current: string =
    route.view === "task" ? "board" : route.view === "department" ? "departments" : route.view === "agent" || route.view === "chat" ? "agents" : route.view === "doc" ? "docs" : route.view === "note" ? "notes" : route.view === "admin" ? `admin/${adminGroup(route.section)[0]}` : route.view;
  const itemId = (r: Route) => (r.view === "admin" ? `admin/${adminGroup(r.section)[0]}` : r.view);
  const runs = new Map(usage?.agents.map((u) => [u.key, u.runs]));
  return (
    <ShellContext.Provider value={{ newTask, role: role ?? "member", ...depts, refreshUser: () => { api<{ user: User }>("GET", "/auth/me").then((r) => onUser(r.user), () => undefined); }, agents, refreshAgents: agentsPoll.reload }}>
      <div className="app" id="app">
        <a className="skip" href="#main" onClick={(e) => { e.preventDefault(); mainRef.current?.focus(); }}>Skip to content</a>
        <header className="shell" ref={shellRef}>
          <span className="prompt">
            <span className="user">{user.username}@hyperhq</span>:<span className="path">{shellPath(route)}</span>$ <span className="cursor" aria-hidden="true">_</span>
          </span>
          {ready && <TeamBar agents={agents} runs={runs} working={working} />}
        </header>
        <div className="body">
          <div className="navcol">
            {ready && <Button variant="primary" onClick={() => newTask()} data-guide="new-task">+ New task</Button>}
            {ready && blocks.map((b) => (
              <Pane key={b.title} className="nav" title={b.title}>
                <nav className="links" aria-label={b.title}>
                  {b.items.filter((i) => !isOff(i.route.view)).map((i) => (
                    <a key={itemId(i.route)} data-guide={`nav-${itemId(i.route)}`} href={href(i.route)} aria-current={current === itemId(i.route) ? "page" : undefined} aria-keyshortcuts={i.key === " " ? undefined : i.key}>
                      <span className="k" aria-hidden="true">{i.key}</span>{i.text}
                      {i.route.view === "inbox" && waiting > 0 && <span className="n" aria-label={`${waiting} waiting`}>{waiting}</span>}
                      {i.route.view === "admin" && i.route.section === "system" && notices > 0 && <span className="n" aria-label={`${notices} open`}>{notices}</span>}
                    </a>
                  ))}
                </nav>
              </Pane>
            ))}
            {!ready && status !== "loading" && user.instance_admin && (
              <Pane className="nav" title="owner">
                <nav className="links" aria-label="owner">
                  <a href={href({ view: "admin", section: "system" })} aria-current={route.view === "admin" ? "page" : undefined}>System</a>
                </nav>
              </Pane>
            )}
            <Pane className="nav navfoot" title="account">
              <a href={href({ view: "me" })} data-guide="nav-me" aria-current={route.view === "me" ? "page" : undefined} aria-keyshortcuts="0">
                <span className="k" aria-hidden="true">0</span>Notifications
              </a>
              <button type="button" className="navbtn" onClick={() => setPopup("settings")}><span className="k" aria-hidden="true"> </span>Settings</button>
              <button type="button" className="navbtn" onClick={() => setPopup("logout")} aria-keyshortcuts="q"><span className="k" aria-hidden="true">q</span>Log out</button>
            </Pane>
          </div>
          {/* Keyed by item: switching never carries a draft over to the next one. */}
          <main className="main" id="main" tabIndex={-1} ref={mainRef}>
            {route.view === "admin" && (role === "admin" || route.section === "system") && <AdminTabs section={route.section} owner={user.instance_admin} company={ready && role === "admin"} />}
            {route.view === "me" ? <Notifications /> : route.view === "admin" && route.section === "system" && user.instance_admin ? <System />
              : status === "no-company" ? (
                <Pane title="no company" h1 className="full">
                  <div className="empty"><p>No company yet.</p><p className="muted">The Owner sets it up with <code>hyperhq admin company-add</code>. Your notifications stay under 0.</p></div>
                </Pane>
              ) : status === "not-member" ? (
                <Pane title="no access" h1 className="full">
                  <div className="empty"><p>You are not a member of this company yet. Ask an admin to add you.</p><p className="muted">Your notifications stay under 0.</p></div>
                </Pane>
              ) : status === "unreachable" ? (
                <Pane title="unreachable" h1 className="full">
                  <div className="empty"><p>The company is not reachable right now.</p><div><Button onClick={() => setAttempt((n) => n + 1)}>Retry</Button></div></div>
                </Pane>
              ) : !ready ? null : isOff(current) ? (
                <Pane title={current} className="full">
                  <div className="empty"><h1>{current === "docs" ? "Docs are" : "The board is"} turned off</h1><p className="muted">An admin can turn it on again under Admin → Settings.</p></div>
                </Pane>
              ) : (
                <>
                  {route.view === "inbox" && <Inbox />}
                  {route.view === "board" && <Board />}
                  {route.view === "task" && <TaskView key={route.id} id={route.id} />}
                  {route.view === "projects" && <CompanyView section="projects" />}
                  {route.view === "docs" && <Docs />}
                  {route.view === "doc" && <DocView key={route.id} id={route.id} />}
                  {route.view === "notes" && <Notes />}
                  {route.view === "note" && <NoteView key={route.id} id={route.id} />}
                  {route.view === "departments" && <Departments />}
                  {route.view === "department" && <DepartmentView key={route.id} id={route.id} />}
                  {route.view === "agents" && <Agents />}
                  {route.view === "agent" && <AgentView key={route.id} id={route.id} />}
                  {route.view === "chat" && <ChatView key={route.id} id={route.id} />}
                  {route.view === "people" && <CompanyView section="members" />}
                  {route.view === "mission" && <CompanyView section="mission" />}
                  {route.view === "costs" && <Costs />}
                  {route.view === "admin" && (role !== "admin" || route.section === "system"
                    ? <SectionPane title="admin"><NotAllowed what={route.section === "system" ? "System" : "Admin"} owner={route.section === "system"} /></SectionPane>
                    : route.section === "connectors" ? <ConnectorsView />
                    : route.section === "secrets" ? <SecretsView />
                    : route.section === "claude" ? <ClaudeAccess />
                    : <CompanyView section={route.section as CompanySection} />)}
                </>
              )}
          </main>
        </div>
        <StatusLine ref={statusRef} live={ready ? liveText(agents.length, live.length, usage) : ""} onHelp={() => setPopup("help")} />
      </div>
      {ready && <Guide user={user} role={role} route={route} />}
      {popup === "help" && <Help close={close} onGuide={() => { resetGuide(user.id); close(); }} />}
      {popup === "settings" && (
        <Modal title="settings" onClose={close}>
          <h3>Appearance</h3>
          <label>Design
            <select disabled aria-describedby="set-theme-h"><option>dark</option></select>
            <span className="hint" id="set-theme-h">Dark is the only design for now. Other designs will be picked here.</span>
          </label>
          <h3>Account</h3>
          <p>Signed in as <span className="vio">{user.username}</span>.</p>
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
      {popup && typeof popup === "object" && <NewTask project={popup.newTask} close={close} />}
    </ShellContext.Provider>
  );
}

/// The sections of the current admin group as tabs; nothing for a group of one. An Owner who is not a company admin sees only Instance.
function AdminTabs({ section, owner, company }: { section: AdminSection; owner: boolean; company: boolean }) {
  const list = groupSections(adminGroup(section)[1], owner).filter((s) => company || s === "system");
  if (list.length < 2) return null;
  return (
    <nav className="tabs full" aria-label={adminGroup(section)[0]}>
      {list.map((s) => (
        <a key={s} href={href({ view: "admin", section: s })} aria-current={s === section ? "page" : undefined}>{ADMIN_SECTIONS.find(([id]) => id === s)![1]}</a>
      ))}
    </nav>
  );
}

/// Running runs now, then month values as /usage and the budgets know them; there is no daily or dollar budget.
export function liveText(agents: number, running: number, usage: Report | null | undefined): string {
  const co = usage?.budgets.find((b) => b.scope === "company");
  const total = usage?.total[0];
  const month = co && co.monthly_tokens > 0
    ? `${Math.round((co.used / co.monthly_tokens) * 100)} % of the token budget`
    : `${((total?.tokens ?? 0) / 1e6).toFixed(1)}M tokens`;
  return `${running ? `● ${running} running` : "○ idle"} · ${agents} agents · ${month} this month`;
}

/// One row: working agents first, then by runs this month, paused ones last; those that do not fit go under +N.
function TeamBar({ agents, runs, working }: { agents: Agent[]; runs: Map<string | null, number>; working: Set<string> }) {
  const busy = (a: Agent) => Number(working.has(a.id));
  const list = agents.slice().sort((a, b) => busy(b) - busy(a) || Number(a.paused) - Number(b.paused) || (runs.get(b.id) ?? 0) - (runs.get(a.id) ?? 0));
  const ref = useRef<HTMLElement>(null);
  // null: measure with everyone shown, then keep as many as fit next to the +N button.
  const [fit, setFit] = useState<number | null>(null);
  const ids = list.map((a) => a.id + busy(a)).join();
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
  const glyph = (a: Agent) => (working.has(a.id) ? <Spinner className="sky" /> : <span className="muted" aria-hidden="true">{a.paused ? "‖" : "○"}</span>);
  const link = (a: Agent) => (
    <a key={a.id} href={href({ view: "agent", id: a.id })} aria-label={working.has(a.id) ? `${a.name}, working` : a.paused ? `${a.name}, paused` : a.name}>
      <Avatar name={a.name} agent bot={a} status={working.has(a.id) ? "running" : undefined} size={16} /><span className="name" aria-hidden="true">{a.name}</span>{glyph(a)}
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
  "Run logs stream: they are polled once a second.",
  "Avatars for people: only agents have a pixel avatar.",
];

function Help({ close, onGuide }: { close: () => void; onGuide: () => void }) {
  const keys = useHotkeyList();
  const rows = (list: Pick<Hotkey, "key" | "text">[]) => list.map((k) => <tr key={k.key}><td>{keyText(k.key)}</td><td>{k.text}</td></tr>);
  return (
    <Modal title="keys" onClose={close} narrow>
      <div className="stack help">
        {keys.page.length > 0 && <><h3>On this page</h3><table><tbody>{rows(keys.page)}</tbody></table></>}
        <h3>Everywhere</h3>
        <table><tbody>{rows([...keys.global, { key: "tab", text: "next control" }, { key: "enter", text: "activate the focused control" }, { key: "esc", text: "leave a field, close this help" }])}</tbody></table>
        <details className="more"><summary>Not yet available</summary><ul className="steps">{NOT_YET.map((t) => <li key={t} className="muted">{t}</li>)}</ul></details>
        <div className="row wrap">
          <Button variant="primary" onClick={close} autoFocus>Close</Button>
          <Button onClick={onGuide}>Show the guide again</Button>
        </div>
      </div>
    </Modal>
  );
}
