import { agentState } from "./bot";
import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { api, ApiError, co, getLive, NEW_VERSION, SESSION_ENDED, type Agent, type SearchHits, type Task, type User } from "./api";
import { ADMIN_GROUPS, ADMIN_SECTIONS, adminGroup, groupSections, href, useRoute, type AdminSection, type Route } from "./router";
import { movePane, useHotkeyHandler, useHotkeyList, useHotkeys, type Hotkey } from "./hotkeys";
import { Dashboard } from "./views/Dashboard";
import { Inbox } from "./views/Inbox";
import { Board } from "./views/Board";
import { TaskView } from "./views/Task";
import { Agents, AgentView } from "./views/Agents";
import { ClaudeAccess, CompanyView, ConnectorsView, HostsView, SecretsView, type CompanySection } from "./views/Company";
import { Costs } from "./views/Costs";
import { Departments, DepartmentView } from "./views/Departments";
import { ChatView } from "./views/Chat";
import { Docs, DocView } from "./views/Docs";
import { Notes, NoteView } from "./views/Notes";
import { Notifications, PasswordForm } from "./views/Notifications";
import { openNotices, System } from "./views/System";
import { NewTask } from "./views/NewTask";
import { Login } from "./views/Login";
import { Avatar, Button, Key, Modal, NARROW, Pane, ShellContext, Spinner, ToastHost, useMedia, useToast } from "./views/common";
import { NotAllowed, SectionPane } from "./views/company/parts";
import { pollsFor, usePoll } from "./poll";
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
  // What a view loaded last is shown again at once, but only to the same person.
  pollsFor(user?.id ?? null);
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

/// The nav blocks for a role. The Dashboard has `d`; keys 1-9 number the other items in order (0 is the notifications); admins get the Admin block, whose System opens the audit log for admins who are not the Owner.
export function navBlocks(role: string, owner: boolean): Block[] {
  const blocks: { title: Block["title"]; items: [Route, string][] }[] = [
    { title: "work", items: [[{ view: "dashboard" }, "Dashboard"], [{ view: "inbox" }, "Inbox"], [{ view: "board" }, "Board"], [{ view: "projects" }, "Projects"], [{ view: "docs" }, "Docs"], [{ view: "notes" }, "Notes"]] },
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
  return blocks.map((b) => ({ title: b.title, items: b.items.map(([route, text]) => ({ key: route.view === "dashboard" ? "d" : ++n <= 9 ? String(n) : " ", route, text })) }));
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
  // No auto-reload: it would lose unsent drafts.
  const [updated, setUpdated] = useState(false);
  useEffect(() => {
    const on = () => setUpdated(true);
    window.addEventListener(NEW_VERSION, on);
    return () => window.removeEventListener(NEW_VERSION, on);
  }, []);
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

  const [popup, setPopup] = useState<null | "help" | "settings" | "logout" | "menu" | { newTask: string }>(null);
  // Narrow screens: the nav column becomes a drawer behind the menu button (g).
  const narrow = useMedia(NARROW);
  // Widened past the breakpoint with the drawer open: the nav column is back, the drawer goes.
  useEffect(() => {
    if (!narrow) setPopup((p) => (p === "menu" ? null : p));
  }, [narrow]);
  const close = () => setPopup(null);
  const newTask = (project?: string) => {
    if (!ready) return toast("No company yet.");
    if (role !== "admin") markSeen(user.id, "task"); // admins: /tasks says whether a task exists
    setPopup({ newTask: project ?? "" });
  };
  const go = (r: Route) => (location.hash = href(r));
  const blocks = navBlocks(role ?? "member", user.instance_admin);
  // The search sits in the nav; on narrow screens that is the drawer, so open it first.
  const searchRef = useRef<HTMLInputElement>(null);
  const focusSearch = () => {
    if (narrow) setPopup("menu");
    setTimeout(() => searchRef.current?.focus());
  };
  // Cmd+K / Ctrl+K as in other work apps; the hotkey handler leaves modified keys alone.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        focusSearch();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  });
  useHotkeyHandler();
  useHotkeys([
    { key: "1-9", text: "go to a section", run: (k) => {
      const item = blocks.flatMap((b) => b.items).find((i) => i.key === k);
      if (!item) return;
      if (isOff(item.route.view)) return toast(`${item.text} is turned off in the company settings.`);
      go(item.route);
    } },
    { key: "d", text: "dashboard", run: () => go({ view: "dashboard" }) },
    { key: "0", text: "notifications", run: () => go({ view: "me" }) },
    { key: "f", text: "search", run: focusSearch },
    { key: "q", text: "log out", run: () => setPopup("logout") },
    ...(narrow ? [{ key: "g", text: "menu", run: () => setPopup("menu"), status: true }] : []),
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
  // In the drawer a click on a link also closes it (the link may point at the page already open).
  const link = (r: Route, text: string, key: string, extra?: React.ReactNode) => (
    <a key={itemId(r)} data-guide={`nav-${itemId(r)}`} href={href(r)} aria-current={current === itemId(r) ? "page" : undefined}
      aria-keyshortcuts={key.trim() ? key : undefined} onClick={popup === "menu" ? close : undefined}>
      <span className="t">{text}</span>{extra}{key.trim() && <kbd className="k" aria-hidden="true">{key}</kbd>}
    </a>
  );
  const onAdmin = route.view === "admin";
  const nav = (
    <div className="navgroups">
      {ready && <Jump inputRef={searchRef} agents={agents} onPick={popup === "menu" ? close : undefined}
        sections={[
          ...blocks.flatMap((b) => b.items).filter((i) => !isOff(i.route.view)),
          // The tabs of the admin groups, so "secrets" or "audit" still finds its page.
          ...(role === "admin" ? ADMIN_SECTIONS.filter(([id]) => adminGroup(id)[1].length > 1 && (id !== "system" || user.instance_admin))
            .map(([section, text]): { text: string; route: Route } => ({ text, route: { view: "admin", section } })) : []),
        ]} />}
      {ready && blocks.map((b) => {
        const links = (
          <nav className="links" aria-label={b.title}>
            {b.items.filter((i) => !isOff(i.route.view)).map((i) => link(i.route, i.text, i.key,
              i.route.view === "inbox" && waiting > 0 ? <span className="n" aria-label={`${waiting} waiting`}>{waiting}</span>
              : i.route.view === "admin" && i.route.section === "system" && notices > 0 ? <span className="n" aria-label={`${notices} open`}>{notices}</span>
              : null))}
          </nav>
        );
        // Admin is the long group: folded unless an admin page is open (or open notices wait in System).
        return b.title === "admin" ? (
          // Keyed by page: the fold is re-applied on every navigation.
          <details key={current} className="navgrp fold" open={onAdmin || undefined}>
            <summary className="navh">admin{notices > 0 && !onAdmin && <span className="n" aria-label={`${notices} open`}>{notices}</span>}</summary>
            {links}
          </details>
        ) : (
          <div key={b.title} className="navgrp"><h2 className="navh">{b.title}</h2>{links}</div>
        );
      })}
      {!ready && status !== "loading" && user.instance_admin && (
        <div className="navgrp"><h2 className="navh">owner</h2>
          <nav className="links" aria-label="owner">{link({ view: "admin", section: "system" }, "System", " ")}</nav>
        </div>
      )}
      <div className="navgrp navfoot">
        <h2 className="navh">account · {user.username}</h2>
        <nav className="links" aria-label="account">
          {link({ view: "me" }, "Notifications", "0")}
          <button type="button" className="navbtn" onClick={() => setPopup("settings")}><span className="t">Settings</span></button>
          <button type="button" className="navbtn" onClick={() => setPopup("logout")} aria-keyshortcuts="q"><span className="t">Log out</span><kbd className="k" aria-hidden="true">q</kbd></button>
        </nav>
      </div>
    </div>
  );
  return (
    <ShellContext.Provider value={{ newTask, role: role ?? "member", ...depts, refreshUser: () => { api<{ user: User }>("GET", "/auth/me").then((r) => onUser(r.user), () => undefined); }, agents, refreshAgents: agentsPoll.reload }}>
      <div className="app" id="app">
        <a className="skip" href="#main" onClick={(e) => { e.preventDefault(); mainRef.current?.focus(); }}>Skip to content</a>
        <header className="shell" ref={shellRef}>
          {narrow && <button type="button" className="btn ghost menubtn" data-guide="menu" onClick={() => setPopup("menu")} aria-label="Menu" aria-keyshortcuts="g">☰</button>}
          <span className="prompt">
            <span className="user">{user.username}@hyperhq</span>:<span className="path">{shellPath(route)}</span>$ <span className="cursor" aria-hidden="true">_</span>
          </span>
          {ready && <TeamBar agents={agents} runs={runs} working={working} />}
          {ready && <Button variant="primary" className="newtask" onClick={() => newTask()} data-guide="new-task">+ New task</Button>}
        </header>
        <div className="body">
          {!narrow && <aside className="navcol">{nav}</aside>}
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
                  {route.view === "dashboard" && <Dashboard />}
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
                    : route.section === "hosts" ? <HostsView />
                    : route.section === "secrets" ? <SecretsView />
                    : route.section === "claude" ? <ClaudeAccess />
                    : <CompanyView section={route.section as CompanySection} />)}
                </>
              )}
          </main>
        </div>
        <StatusLine ref={statusRef} live={ready ? liveText(agents.length, live.length, usage) : ""} onHelp={() => setPopup("help")} updated={updated} />
      </div>
      {ready && <Guide user={user} role={role} route={route} />}
      {popup === "help" && <Help close={close} onGuide={() => { resetGuide(user.id); close(); }} />}
      {popup === "menu" && <Modal title="menu" onClose={close} drawer>{nav}</Modal>}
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
  const glyph = (a: Agent) => {
    const s = agentState(a, working.has(a.id));
    if (s === "running") return <Spinner className="sky" />;
    if (s === "blocked") return <span className="danger" aria-hidden="true">!</span>;
    return <span className="muted" aria-hidden="true">{s === "paused" ? "‖" : "○"}</span>;
  };
  const label = { running: "working", blocked: "blocked", paused: "paused", idle: "" };
  const link = (a: Agent) => {
    const s = agentState(a, working.has(a.id));
    return (
      <a key={a.id} href={href({ view: "agent", id: a.id })} aria-label={label[s] ? `${a.name}, ${label[s]}` : a.name}>
        <Avatar name={a.name} agent bot={a} status={s} size={16} /><span className="name" aria-hidden="true">{a.name}</span>{glyph(a)}
      </a>
    );
  };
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

function StatusLine({ ref, live, onHelp, updated }: { ref: React.Ref<HTMLElement>; live: string; onHelp: () => void; updated: boolean }) {
  const keys = useHotkeyList();
  const shown = [...keys.page, ...keys.global].filter((k) => k.status);
  return (
    <footer className="status" ref={ref}>
      {shown.map((k) => k.key === "?" ? (
        <button key="?" type="button" className="key" onClick={onHelp} aria-keyshortcuts="?"><b>?</b><span>{k.text}</span></button>
      ) : (
        <span key={k.key} className="key"><b><Key k={k.key} /></b><span>{k.text}</span></span>
      ))}
      <span className="live">{live}</span>
      {updated && <ReloadHint />}
    </footer>
  );
}

/// The server runs a newer version than this tab's bundle.
export function ReloadHint() {
  return (
    <button type="button" className="key reload" onClick={() => location.reload()}><b>reload</b><span>new version available</span></button>
  );
}

function Help({ close, onGuide }: { close: () => void; onGuide: () => void }) {
  const keys = useHotkeyList();
  const rows = (list: Pick<Hotkey, "key" | "text">[]) => list.map((k) => <tr key={k.key}><td><Key k={k.key} /></td><td>{k.text}</td></tr>);
  return (
    <Modal title="keys" onClose={close} narrow>
      <div className="stack help">
        {keys.page.length > 0 && <><h3>On this page</h3><table><tbody>{rows(keys.page)}</tbody></table></>}
        <h3>Everywhere</h3>
        <table><tbody>{rows([...keys.global, { key: "⌘K", text: "search (also Ctrl+K)" }, { key: "tab", text: "next control" }, { key: "enter", text: "activate the focused control" }, { key: "esc", text: "leave a field, close this help" }])}</tbody></table>
        <div className="row wrap">
          <Button variant="primary" onClick={close} autoFocus>Close</Button>
          <Button onClick={onGuide}>Show the guide again</Button>
        </div>
      </div>
    </Modal>
  );
}

export interface JumpItem { text: string; hint: string; route: Route; snippet?: string; key?: string }
export interface JumpGroup { label: string; items: JumpItem[] }

/// The search hits: every word must appear in the text, sections and agents before tasks, at most 8.
export function jumpHits(items: JumpItem[], query: string): JumpItem[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  return items.filter((i) => words.every((w) => i.text.toLowerCase().includes(w))).slice(0, 8);
}

const status = (s: string | null) => (s ? ` · ${s.replace(/_/g, " ")}` : "");

/// The title hits first, then the server's full-text hits grouped by kind; a task already among
/// the title hits is not repeated.
export function jumpGroups(local: JumpItem[], found: SearchHits | undefined): JumpGroup[] {
  const shown = new Set(local.map((i) => href(i.route)));
  const task = (id: string): Route => ({ view: "task", id });
  const groups: JumpGroup[] = [{ label: "", items: local }];
  if (found) groups.push(
    { label: "tasks", items: found.tasks.filter((h) => !shown.has(href(task(h.id))))
      .map((h) => ({ text: h.title, hint: `task${status(h.status)}`, route: task(h.id), snippet: h.snippet })) },
    { label: "comments", items: found.comments.map((h) => ({ text: h.title, hint: `comment on a task${status(h.status)}`, route: task(h.task_id ?? ""), snippet: h.snippet, key: `comment:${h.id}` })) },
    { label: "documents", items: found.documents.map((h) => ({ text: h.title, hint: "document", route: { view: "doc", id: h.id }, snippet: h.snippet })) },
    { label: "result files", items: found.results.map((h) => ({ text: h.id, hint: `result of ${h.title}`, route: task(h.task_id ?? ""), key: `result:${h.task_id}/${h.id}` })) },
  );
  return groups.filter((g) => g.items.length > 0);
}

/// A snippet split at its match marks (\u0002 … \u0003); odd parts are matches.
export function snippetParts(snippet: string): string[] {
  return snippet.split(/[\u0002\u0003]/);
}

/// The search at the top of the nav: jumps to a section, an agent or a task by title, and finds
/// words in tasks, comments, documents and result file names (`GET /search`). Tasks load when the
/// field gets the focus.
function Jump({ inputRef, sections, agents, onPick }: {
  inputRef: RefObject<HTMLInputElement | null>; sections: { text: string; route: Route }[]; agents: Agent[]; onPick?: () => void;
}) {
  const [q, setQ] = useState("");
  const [at, setAt] = useState(0);
  const [open, setOpen] = useState(false);
  const [tasks, setTasks] = useState<Task[]>([]);
  const [found, setFound] = useState<SearchHits>();
  const load = () => {
    setOpen(true);
    (co("GET", "/tasks") as Promise<Task[]>).then(setTasks, () => undefined);
  };
  // Asks the server once typing pauses; an answer to an older query never lands.
  useEffect(() => {
    const term = q.trim();
    if (!term) return setFound(undefined);
    let live = true;
    const t = setTimeout(() => {
      (co("GET", `/search?q=${encodeURIComponent(term)}`) as Promise<SearchHits>).then((h) => live && setFound(h), () => undefined);
    }, 150);
    return () => { live = false; clearTimeout(t); };
  }, [q]);
  const items: JumpItem[] = [
    ...sections.map((s) => ({ text: s.text, hint: "section", route: s.route })),
    ...agents.map((a): JumpItem => ({ text: a.name, hint: "agent", route: { view: "agent", id: a.id } })),
    ...tasks.map((t): JumpItem => ({ text: t.title, hint: `task · ${t.status.replace(/_/g, " ")}`, route: { view: "task", id: t.id } })),
  ];
  const groups = jumpGroups(jumpHits(items, q), found);
  const hits = groups.flatMap((g) => g.items);
  const pick = (i: JumpItem | undefined) => {
    if (!i) return;
    location.hash = href(i.route);
    setQ("");
    inputRef.current?.blur();
    onPick?.();
  };
  const shown = open && q.trim() !== "";
  let n = -1;
  return (
    <div className="jump">
      <input ref={inputRef} type="search" role="combobox" aria-label="Search sections, agents, tasks, comments, documents and result files" placeholder="search" autoComplete="off" spellCheck={false}
        aria-expanded={shown} aria-controls="jump-list" aria-activedescendant={shown && hits[at] ? `jump-${at}` : undefined}
        value={q} onFocus={load} onBlur={() => setOpen(false)}
        onChange={(e) => { setQ(e.target.value); setAt(0); setOpen(true); }}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            setAt((n) => Math.max(0, Math.min(hits.length - 1, n + (e.key === "ArrowDown" ? 1 : -1))));
          } else if (e.key === "Enter") {
            e.preventDefault();
            pick(hits[at]);
          } else if (e.key === "Escape" && q) {
            e.stopPropagation();
            setQ("");
          }
        }} />
      <kbd className="k" aria-hidden="true">f</kbd>
      {shown && (
        <ul className="jlist" id="jump-list" role="listbox" aria-label="Results">
          {hits.length === 0 ? <li className="muted" role="option" aria-disabled="true" aria-selected="false">nothing found</li> : groups.map((g) => [
            g.label && <li key={`g:${g.label}`} className="jgroup" role="presentation">{g.label}</li>,
            ...g.items.map((h) => {
              const i = ++n;
              return (
                // mousedown, not click: the field's blur would close the list first.
                <li key={h.key ?? href(h.route)} id={`jump-${i}`} role="option" aria-selected={i === at} onMouseDown={(e) => { e.preventDefault(); pick(h); }} onMouseEnter={() => setAt(i)}>
                  <span className="t">{h.text}</span><span className="muted">{h.hint}</span>
                  {h.snippet && <span className="snip">{snippetParts(h.snippet).map((p, j) => (j % 2 ? <mark key={j}>{p}</mark> : p))}</span>}
                </li>
              );
            }),
          ])}
        </ul>
      )}
    </div>
  );
}
