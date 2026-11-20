import { Component, useEffect, useRef, useState, type ReactNode } from "react";
import { co, type User } from "../api";
import { adminDone, adminLoaded, finished, FRESH, greets, GUIDE_EVENT, GUIDE_SEED, guideKey, loadGuide, markSeen, nextStep, pollEvery, saveGuide, STEPS, trackFor, visitedStep, type AdminData, type Step } from "../guide";
import { usePoll } from "../poll";
import { href, type Route } from "../router";
import { Avatar, Button, useShell } from "./common";
import "./Guide.css";

const HELLO = "Hi, I'm Hypi! I'll show you around – one small step at a time. ";
const DONE = {
  admin: "All set – your company is ready to work. You'll find me again under ? (help).",
  member: "That's the tour. You'll find me again under ? (help).",
};

/// Make the element with `data-guide="<id>"` glow once it is on the page (pages load their data first):
/// up to 20 tries 200 ms apart; the glow ends on the first click or focus inside, or after 8 s.
function glow(id: string) {
  let tries = 0;
  const find = () => {
    // On narrow screens the nav sits in a drawer: point at the menu button instead.
    const el = document.querySelector<HTMLElement>(`[data-guide="${id}"]`)
      ?? (id.startsWith("nav-") ? document.querySelector<HTMLElement>('[data-guide="menu"]') : null);
    if (!el) {
      if (++tries < 20) setTimeout(find, 200);
      return;
    }
    el.classList.add("guide-glow");
    el.scrollIntoView({ block: "center" });
    const off = () => {
      el.classList.remove("guide-glow");
      el.removeEventListener("pointerdown", off);
      el.removeEventListener("focusin", off);
    };
    el.addEventListener("pointerdown", off);
    el.addEventListener("focusin", off);
    setTimeout(off, 8000);
  };
  setTimeout(find, 100);
}

async function fetchAdmin(): Promise<AdminData> {
  const get = <T,>(path: string) => (co("GET", path) as Promise<T>).catch(() => null);
  const [credentials, mission, goals, chats, connectors, members, tasks] = await Promise.all([
    get<AdminData["credentials"]>("/credentials"), get<AdminData["mission"]>("/mission"), get<unknown[]>("/goals"),
    get<{ created_by: string }[]>("/chats"), get<unknown[]>("/connectors"), get<unknown[]>("/members"), get<unknown[]>("/tasks"),
  ]);
  return { credentials, mission, goals, chats, connectors, members, tasks };
}

/// Hypi, the onboarding guide: a scripted pixel mascot in the bottom-right corner. Admins get the setup
/// steps (ticked from the company's data), everyone else a short tour (ticked by visiting).
export function Guide(props: { user: User; role: string; route: Route }) {
  return <Quiet><Hypi {...props} /></Quiet>;
}

/// A broken guide must never blank the whole page: it disappears instead.
class Quiet extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    return this.state.failed ? null : this.props.children;
  }
}

function Hypi({ user, role, route }: { user: User; role: string; route: Route }) {
  const { agents } = useShell();
  const track = trackFor(role);
  const steps = STEPS[track];
  const [stored, setStored] = useState(() => loadGuide(user.id));
  const [firstVisit] = useState(() => stored === null);
  useEffect(() => {
    const again = () => setStored(loadGuide(user.id));
    // Another tab's change (null key: storage cleared).
    const other = (e: StorageEvent) => { if (e.key === null || e.key === guideKey(user.id)) again(); };
    window.addEventListener(GUIDE_EVENT, again);
    window.addEventListener("storage", other);
    return () => { window.removeEventListener(GUIDE_EVENT, again); window.removeEventListener("storage", other); };
  }, [user.id]);
  const st = stored ?? FRESH;
  // Read before write: another tab may have closed or skipped meanwhile.
  const save = (patch: Partial<typeof st>) => saveGuide(user.id, { ...(loadGuide(user.id) ?? st), ...patch });

  // The tour counts visits even while the guide is collapsed or closed.
  useEffect(() => {
    const step = track === "member" ? visitedStep(route) : null;
    if (step) markSeen(user.id, step);
  }, [track, route, user.id]);

  // After "Show me" Hypi shrinks out of the way and comes back once the step is done: watched closely
  // for a minute, then at the normal pace, given up after 15 minutes (a click on the robot always works).
  const [pointing, setPointing] = useState(false);
  const [fast, setFast] = useState(false);
  useEffect(() => {
    if (!pointing) return;
    setFast(true);
    const slow = setTimeout(() => setFast(false), 60_000);
    const stop = setTimeout(() => setPointing(false), 15 * 60_000);
    return () => { clearTimeout(slow); clearTimeout(stop); };
  }, [pointing]);
  const [settled, setSettled] = useState(false);
  const active = track === "admin" && !st.closed;
  const poll = usePoll(async () => (active ? fetchAdmin() : null), pollEvery({ active, pointing, fast, collapsed: st.collapsed, all: settled }), [active]);
  const at = href(route);
  // Not a usePoll dependency: that would blank the data, and Hypi with it, on every page change.
  const mounted = useRef(false);
  useEffect(() => {
    if (!mounted.current) return void (mounted.current = true);
    if (active && !settled && (!st.collapsed || pointing)) poll.reload();
  }, [at, st.collapsed]); // eslint-disable-line react-hooks/exhaustive-deps
  const admin = poll.data;
  const done = track === "admin" ? (admin ? adminDone(admin, user.id) : null) : new Set(st.seen);
  const count = done?.size ?? -1;
  const before = useRef(count);
  useEffect(() => {
    if (pointing && before.current >= 0 && count > before.current) {
      setPointing(false);
      save({ collapsed: false });
    }
    before.current = count;
  }, [count]); // eslint-disable-line react-hooks/exhaustive-deps
  const all = done !== null && finished(steps, done, st.skipped);
  useEffect(() => setSettled(all), [all]);
  // First look: an admin whose setup is complete never sees the guide; anyone else has now started it.
  // An admin's first look waits for every check to answer, so one failed request cannot open it.
  const decided = stored !== null || (track === "admin" ? admin !== null && adminLoaded(admin) : true);
  useEffect(() => {
    // Read fresh: a visit stored in this same commit must not be overwritten.
    if (!decided || done === null || loadGuide(user.id) !== null) return;
    saveGuide(user.id, all && track === "admin" ? { ...FRESH, closed: true } : FRESH);
  }, [decided, all, track, user.id]); // eslint-disable-line react-hooks/exhaustive-deps

  const next = done ? nextStep(steps, done, st.skipped) : null;
  const fresh = done !== null && greets(firstVisit, done, st.skipped);
  const ownerOnly = (s: Step) => s.id === "invite" && !user.instance_admin;
  const line = all || !next ? DONE[track] : `${fresh ? HELLO : ""}${next.say}${ownerOnly(next) ? " Only the Owner adds people – ask them." : ""}`;

  // Hypi looks lively for a moment whenever it says something new.
  // Shrinking or opening Hypi removes the focused button: hand the focus to its counterpart.
  const box = useRef<HTMLElement>(null);
  const focusNext = useRef(false);
  useEffect(() => {
    if (!focusNext.current) return;
    focusNext.current = false;
    box.current?.querySelector("button")?.focus();
  });
  const shrink = () => { focusNext.current = true; save({ collapsed: true }); };

  const [talking, setTalking] = useState(true);
  useEffect(() => {
    setTalking(true);
    const t = setTimeout(() => setTalking(false), 1500);
    return () => clearTimeout(t);
  }, [line]);

  // Hidden only while a complete admin setup may still close it for good on the first look; a failed
  // check alone never hides Hypi.
  if (st.closed || done === null || (stored === null && all && track === "admin")) return null;
  const bot = <Avatar name="Hypi" agent bot={{ avatar: GUIDE_SEED, role: null, paused: false }} size={st.collapsed ? 32 : 64} status={talking ? "running" : "idle"} />;
  if (st.collapsed) {
    return (
      <aside className="guide mini" aria-label="Getting started" ref={box}>
        <button type="button" className="guide-bot" aria-label="Open the guide" onClick={() => { setPointing(false); focusNext.current = true; save({ collapsed: false }); }}>{bot}</button>
      </aside>
    );
  }
  const show = (s: Step) => {
    const to: Route | undefined = s.go === "agent" ? (agents[0] ? { view: "agent", id: agents[0].id } : { view: "agents" }) : s.go;
    if (to) location.hash = href(to);
    setPointing(true);
    shrink();
    glow(s.glow);
  };
  const mark = (s: Step) => (done.has(s.id) ? ["✓", "done"] : st.skipped.includes(s.id) ? ["–", "skipped"] : ["○", "open"]);
  return (
    <aside className="guide" aria-label="Getting started" ref={box}>
      <div className="guide-head">
        {bot}
        <p className="guide-who"><b>Hypi</b> <span className="muted">· {all || !next ? "all set" : `step ${steps.indexOf(next) + 1} of ${steps.length}`}</span></p>
        <Button variant="ghost" size="sm" className="guide-later" onClick={shrink} aria-label="Later: shrink the guide" title="Later">–</Button>
      </div>
      <p className="guide-say" aria-live="polite">{line}</p>
      <div className="row wrap">
        {all || !next ? (
          <Button variant="primary" size="sm" onClick={() => save({ closed: true })}>Close</Button>
        ) : (
          <>
            {!ownerOnly(next) && <Button variant="primary" size="sm" onClick={() => show(next)}>Show me</Button>}
            <Button size="sm" onClick={() => save({ skipped: [...st.skipped, next.id] })}>Skip step</Button>
            <Button size="sm" onClick={shrink}>Later</Button>
          </>
        )}
      </div>
      <ul className="guide-steps">
        {steps.map((s) => {
          const [glyph, state] = mark(s);
          return (
            <li key={s.id} className={state}>
              <button type="button" onClick={() => show(s)} disabled={ownerOnly(s)}>
                <span aria-hidden="true">{glyph}</span> {s.title}{s.optional && <span className="muted"> · optional</span>}<span className="sr">, {state}</span>
              </button>
            </li>
          );
        })}
      </ul>
      {!all && next && <Button variant="ghost" size="sm" onClick={() => save({ closed: true })}>Close guide</Button>}
    </aside>
  );
}
