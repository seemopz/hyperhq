import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { api, ApiError, co, getLive, SESSION_ENDED, type Agent, type Task, type User } from "./api";
import { ADMIN_SECTIONS, href, useRoute, type Route } from "./router";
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

/// The nav blocks for a role. Keys 1-9 number the items in order (0 is the notifications); admins get the Admin block, System only for the Owner.
export function navBlocks(role: string, owner: boolean): Block[] {
  const blocks: { title: Block["title"]; items: [Route, string][] }[] = [
    { title: "work", items: [[{ view: "inbox" }, "Inbox"], [{ view: "board" }, "Board"], [{ view: "projects" }, "Projects"], [{ view: "docs" }, "Docs"], [{ view: "notes" }, "Notes"]] },
    { title: "team", items: [[{ view: "departments" }, "Departments"], [{ view: "agents" }, "Agents"], [{ view: "people" }, "People"]] },
    { title: "company", items: [[{ view: "mission" }, "Mission & goals"], [{ view: "costs" }, "Costs"]] },
  ];
  if (role === "admin") {
    blocks.push({
      title: "admin",
      items: ADMIN_SECTIONS.filter(([id]) => id !== "system" || owner).map(([section, text]): [Route, string] => [{ view: "admin", section }, text]),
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
  // On phones it also closes the menu drawer.
  const mainRef = useRef<HTMLElement>(null);
  const first = useRef(true);
  const [drawer, setDrawer] = useState(false);
  // The admin group folds away (the sidebar fits a laptop screen); it is open on admin pages until folded by hand.
  const [adminOpen, setAdminOpen] = useState<boolean | null>(null);
  const adminShown = adminOpen ?? route.view === "admin";
  useEffect(() => {
    window.scrollTo(0, 0);
    setDrawer(false);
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
    setPopup({ newTask: project ?? "" });
  };
  const go = (r: Route) => (location.hash = href(r));
  const blocks = navBlocks(role ?? "member", user.instance_admin);
  const searchRef = useRef<HTMLInputElement>(null);
  useHotkeyHandler();
  useHotkeys([
    { key: "1-9", text: "go to a section", run: (k) => {
      const item = blocks.flatMap((b) => b.items).find((i) => i.key === k);
      if (!item) return;
      if (isOff(item.route.view)) return toast(`${item.text} is turned off in the company settings.`);
      go(item.route);
    } },
    { key: "0", text: "notifications", run: () => go({ view: "me" }) },
    { key: "f", text: "search", run: () => searchRef.current?.focus() },
    { key: "q", text: "log out", run: () => setPopup("logout") },
    { key: "[/]", text: "previous or next card", run: (k) => movePane(k === "]" ? 1 : -1) },
    { key: "?", text: "keyboard shortcuts", run: () => setPopup("help") },
  ], "global");

  // The nav item a page belongs to.
  const current: string =
    route.view === "task" ? "board" : route.view === "department" ? "departments" : route.view === "agent" || route.view === "chat" ? "agents" : route.view === "doc" ? "docs" : route.view === "note" ? "notes" : route.view === "admin" ? `admin/${route.section}` : route.view;
  const itemId = (r: Route) => (r.view === "admin" ? `admin/${r.section}` : r.view);
  const runs = new Map(usage?.agents.map((u) => [u.key, u.runs]));
  const sections = blocks.flatMap((b) => b.items).filter((i) => !isOff(i.route.view));
  return (
    <ShellContext.Provider value={{ newTask, role: role ?? "member", ...depts, refreshUser: () => { api<{ user: User }>("GET", "/auth/me").then((r) => onUser(r.user), () => undefined); }, agents, refreshAgents: agentsPoll.reload }}>
      <div className="app" id="app">
        <a className="skip" href="#main" onClick={(e) => { e.preventDefault(); mainRef.current?.focus(); }}>Skip to content</a>
        <aside className={drawer ? "sidebar open" : "sidebar"} id="sidebar" aria-label="Sections" onKeyDown={(e) => { if (e.key === "Escape") setDrawer(false); }}>
          <a className="brand" href={href({ view: "inbox" })}><span className="logo" aria-hidden="true">H</span>HyperHQ</a>
          {ready && blocks.map((b) => (
            <nav key={b.title} className="navgrp" aria-labelledby={`nav-${b.title}`}>
              {b.title === "admin" ? (
                <h2 id={`nav-${b.title}`}>
                  <button type="button" className="navfold" aria-expanded={adminShown} onClick={() => setAdminOpen(!adminShown)}>
                    {b.title}{!adminShown && notices > 0 && <span className="n" aria-label={`${notices} open`}>{notices}</span>}
                  </button>
                </h2>
              ) : <h2 id={`nav-${b.title}`}>{b.title}</h2>}
              {(b.title !== "admin" || adminShown) && b.items.filter((i) => !isOff(i.route.view)).map((i) => (
                <a key={itemId(i.route)} href={href(i.route)} aria-current={current === itemId(i.route) ? "page" : undefined} aria-keyshortcuts={i.key === " " ? undefined : i.key}>
                  {i.text}
                  {i.route.view === "inbox" && waiting > 0 && <span className="n" aria-label={`${waiting} waiting`}>{waiting}</span>}
                  {i.route.view === "admin" && i.route.section === "system" && notices > 0 && <span className="n" aria-label={`${notices} open`}>{notices}</span>}
                  {i.key !== " " && <kbd className="kbd" aria-hidden="true">{i.key}</kbd>}
                </a>
              ))}
            </nav>
          ))}
          {!ready && status !== "loading" && user.instance_admin && (
            <nav className="navgrp" aria-labelledby="nav-owner">
              <h2 id="nav-owner">owner</h2>
              <a href={href({ view: "admin", section: "system" })} aria-current={route.view === "admin" ? "page" : undefined}>System</a>
            </nav>
          )}
          <div className="sidefoot">
            {ready && <p className="live">{live.length > 0 ? <Spinner className="sky" /> : null}{liveText(agents.length, live.length, usage)}</p>}
            <div className="me"><Avatar name={user.name || user.username} size={24} /><span>{user.name || user.username}</span></div>
            <nav className="navgrp" aria-label="Account">
              <a href={href({ view: "me" })} aria-current={route.view === "me" ? "page" : undefined} aria-keyshortcuts="0">Notifications<kbd className="kbd" aria-hidden="true">0</kbd></a>
              <button type="button" className="navbtn" onClick={() => setPopup("settings")}>Settings</button>
              <button type="button" className="navbtn" onClick={() => setPopup("logout")} aria-keyshortcuts="q">Log out<kbd className="kbd" aria-hidden="true">q</kbd></button>
            </nav>
          </div>
        </aside>
        <div className={drawer ? "scrim open" : "scrim"} onClick={() => setDrawer(false)} aria-hidden="true" />
        <div className="appmain">
          <header className="topbar">
            <Button variant="ghost" className="menu" aria-label={waiting > 0 ? `Menu, ${waiting} waiting in the inbox` : "Menu"} aria-expanded={drawer} aria-controls="sidebar" onClick={() => setDrawer(!drawer)}>☰{waiting > 0 && <span className="n" aria-hidden="true">{waiting}</span>}</Button>
            {ready && <Jump inputRef={searchRef} sections={sections} agents={agents} />}
            {ready && <TeamBar agents={agents} runs={runs} working={working} />}
            <Button variant="ghost" className="push" aria-label="Keyboard shortcuts" aria-keyshortcuts="?" onClick={() => setPopup("help")}>?</Button>
            {ready && <Button variant="primary" className="newtask" aria-label="New task" onClick={() => newTask()}>+<span className="lbl"> New task</span></Button>}
          </header>
          {/* Keyed by item: switching never carries a draft over to the next one. */}
          <main className="main" id="main" tabIndex={-1} ref={mainRef}>
            {route.view === "me" ? <Notifications /> : route.view === "admin" && route.section === "system" && user.instance_admin ? <System />
              : status === "no-company" ? (
                <Pane title="No company" h1 className="full">
                  <div className="empty"><p>No company yet.</p><p className="muted">The Owner sets it up with <code>hyperhq admin company-add</code>. Your notifications stay under Notifications.</p></div>
                </Pane>
              ) : status === "not-member" ? (
                <Pane title="No access" h1 className="full">
                  <div className="empty"><p>You are not a member of this company yet. Ask an admin to add you.</p><p className="muted">Your notifications stay under Notifications.</p></div>
                </Pane>
              ) : status === "unreachable" ? (
                <Pane title="Unreachable" h1 className="full">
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
      </div>
      {popup === "help" && <Help close={close} />}
      {popup === "settings" && (
        <Modal title="Settings" onClose={close}>
          <h3>Appearance</h3>
          <label>Design
            <select disabled aria-describedby="set-theme-h"><option>Fresh</option></select>
            <span className="hint" id="set-theme-h">Light or dark follows your system setting.</span>
          </label>
          <h3>Account</h3>
          <p>Signed in as <b>{user.username}</b>.</p>
          <details className="more"><summary>Change password</summary><PasswordForm /></details>
          <div><Button variant="primary" onClick={close}>Close</Button></div>
        </Modal>
      )}
      {popup === "logout" && (
        <Modal title="Log out" onClose={close} narrow>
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

/// Running runs now, then month values as /usage and the budgets know them; there is no daily or dollar budget.
export function liveText(agents: number, running: number, usage: Report | null | undefined): string {
  const co = usage?.budgets.find((b) => b.scope === "company");
  const total = usage?.total[0];
  const month = co && co.monthly_tokens > 0
    ? `${Math.round((co.used / co.monthly_tokens) * 100)} % of the token budget`
    : `${((total?.tokens ?? 0) / 1e6).toFixed(1)}M tokens`;
  return `${running ? `${running} running` : "Idle"} · ${agents} agents · ${month} this month`;
}

export interface JumpItem { text: string; hint: string; route: Route }

/// The search hits: every word must appear in the text, sections and agents before tasks, at most 8.
export function jumpHits(items: JumpItem[], query: string): JumpItem[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  return items.filter((i) => words.every((w) => i.text.toLowerCase().includes(w))).slice(0, 8);
}

/// The search in the top bar: jumps to a section, an agent or a task. Tasks load when the field gets the focus.
// shortcut: searches titles on the client; a server search is worth it once a company has thousands of tasks.
function Jump({ inputRef, sections, agents }: { inputRef: RefObject<HTMLInputElement | null>; sections: { text: string; route: Route }[]; agents: Agent[] }) {
  const [q, setQ] = useState("");
  const [at, setAt] = useState(0);
  const [open, setOpen] = useState(false);
  const [tasks, setTasks] = useState<Task[]>([]);
  const load = () => {
    setOpen(true);
    (co("GET", "/tasks") as Promise<Task[]>).then(setTasks, () => undefined);
  };
  const items: JumpItem[] = [
    ...sections.map((s) => ({ text: s.text, hint: "Section", route: s.route })),
    ...agents.map((a): JumpItem => ({ text: a.name, hint: "Agent", route: { view: "agent", id: a.id } })),
    ...tasks.map((t): JumpItem => ({ text: t.title, hint: `Task · ${t.status.replace(/_/g, " ")}`, route: { view: "task", id: t.id } })),
  ];
  const hits = jumpHits(items, q);
  const pick = (i: JumpItem | undefined) => {
    if (!i) return;
    location.hash = href(i.route);
    setQ("");
    inputRef.current?.blur();
  };
  // Cmd+K / Ctrl+K as in other work apps; the hotkey handler leaves modified keys alone.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        inputRef.current?.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [inputRef]);
  const shown = open && q.trim() !== "";
  return (
    <div className="jump">
      <span className="glass" aria-hidden="true">⌕</span>
      <input ref={inputRef} type="search" role="combobox" aria-label="Search sections, agents and tasks" placeholder="Search…" autoComplete="off"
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
      <kbd className="kbd" aria-hidden="true">f</kbd>
      {shown && (
        <ul className="jlist" id="jump-list" role="listbox" aria-label="Results">
          {hits.length === 0 ? <li className="muted" role="option" aria-disabled="true" aria-selected="false">Nothing found</li> : hits.map((h, i) => (
            // mousedown, not click: the field's blur would close the list first.
            <li key={href(h.route)} id={`jump-${i}`} role="option" aria-selected={i === at} onMouseDown={(e) => { e.preventDefault(); pick(h); }} onMouseEnter={() => setAt(i)}>
              <span>{h.text}</span><span className="muted">{h.hint}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/// One row of avatars: working agents first, then by runs this month, paused ones last; those that do not fit go under +N.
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
    const gap = 6, more = 40;
    const widths = [...box.querySelectorAll<HTMLElement>(":scope > a")].map((a) => a.offsetWidth);
    const room = box.clientWidth;
    const all = widths.reduce((s, w) => s + w, 0) + gap * Math.max(0, widths.length - 1);
    if (all <= room) return setFit(widths.length);
    let used = more, n = 0;
    while (n < widths.length && used + widths[n] + gap <= room) used += widths[n++] + gap;
    setFit(n);
  }, [fit, ids]);
  const shown = fit ?? list.length;
  const link = (a: Agent) => (
    <a key={a.id} href={href({ view: "agent", id: a.id })} title={a.name} aria-label={working.has(a.id) ? `${a.name}, working` : a.paused ? `${a.name}, paused` : a.name}>
      <Avatar name={a.name} agent bot={a} status={working.has(a.id) ? "running" : undefined} size={24} /><span className="name" aria-hidden="true">{a.name}</span>
      {(working.has(a.id) || a.paused) && <span className={working.has(a.id) ? "tdot" : "tdot paused"} aria-hidden="true" />}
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

// Backend gaps the design waits for; listed in the help so nobody looks for them in vain.
const NOT_YET = [
  "Run logs stream: they are polled once a second.",
  "Avatars for people: only agents have a pixel avatar.",
];

function Help({ close }: { close: () => void }) {
  const keys = useHotkeyList();
  const rows = (list: Pick<Hotkey, "key" | "text">[]) => list.map((k) => <tr key={k.key}><td><kbd>{keyText(k.key)}</kbd></td><td>{k.text}</td></tr>);
  return (
    <Modal title="Keyboard shortcuts" onClose={close} narrow>
      <div className="stack help">
        {keys.page.length > 0 && <><h3>On this page</h3><table><tbody>{rows(keys.page)}</tbody></table></>}
        <h3>Everywhere</h3>
        <table><tbody>{rows([...keys.global, { key: "⌘K", text: "search (also Ctrl+K)" }, { key: "tab", text: "next control" }, { key: "enter", text: "activate the focused control" }, { key: "esc", text: "leave a field, close this help" }])}</tbody></table>
        <details className="more"><summary>Not yet available</summary><ul className="steps">{NOT_YET.map((t) => <li key={t} className="muted">{t}</li>)}</ul></details>
        <div><Button variant="primary" onClick={close} autoFocus>Close</Button></div>
      </div>
    </Modal>
  );
}
