// Hypi, the onboarding guide (docs/superpowers/specs/2026-11-15-onboarding-guide-design.md): the steps of
// both tracks, when an admin step counts as done, and the progress kept in this browser.
import type { Route } from "./router";

export type Track = "admin" | "member";

/// One step: what Hypi says, where "Show me" goes ("agent": the first agent's page; none: stay) and
/// the `data-guide` id of the thing that glows.
export interface Step { id: string; title: string; say: string; optional?: boolean; go?: Route | "agent"; glow: string }

/// The mascot's bot seed (web/src/bot.ts).
export const GUIDE_SEED = "hypi-48";
/// Fired on `window` after every stored change, so the guide re-reads.
export const GUIDE_EVENT = "hyperhq:guide";

export const STEPS: Record<Track, Step[]> = {
  admin: [
    { id: "claude", title: "Claude access", say: "Agents need a Claude account to work. Add a token under Claude access – it stays in the vault.", go: { view: "admin", section: "claude" }, glow: "add-credential" },
    { id: "mission", title: "Mission", say: "Give your company a mission. Every agent reads it before it starts.", go: { view: "mission" }, glow: "mission-edit" },
    { id: "goals", title: "Goals", say: "Add a first goal, so tasks have something to aim at.", go: { view: "mission" }, glow: "goal-new" },
    { id: "chat", title: "Chat with an agent", say: "Say hello to one of your agents. A chat is the quickest way to see how it thinks.", go: "agent", glow: "agent-chat" },
    { id: "connector", title: "A first connector", say: "Connectors give agents tools, like GitHub. Pick a preset and paste the token right there.", optional: true, go: { view: "admin", section: "connectors" }, glow: "new-connector" },
    { id: "invite", title: "Invite a person", say: "Work is better together. Add a colleague under People.", optional: true, go: { view: "people" }, glow: "add-person" },
    { id: "task", title: "A first task", say: "Now give the team real work: write a first task and pick who does it.", glow: "new-task" },
  ],
  member: [
    { id: "inbox", title: "Inbox", say: "Your inbox shows what waits for you: questions, approvals, mentions.", glow: "nav-inbox" },
    { id: "board", title: "Board", say: "The board has every task, sorted by status.", glow: "nav-board" },
    { id: "chat", title: "Chat with an agent", say: "Open Agents, pick one and press Chat to talk to it.", glow: "nav-agents" },
    { id: "task", title: "Your own task", say: "Anything for the team goes into a task. Try + New task.", glow: "new-task" },
    { id: "notify", title: "Notifications", say: "Last one: choose how HyperHQ tells you about news, under Notifications.", glow: "nav-me" },
  ],
};

export function trackFor(role: string): Track {
  return role === "admin" ? "admin" : "member";
}

/// What the admin checks fetch; null where a request failed.
export interface AdminData {
  credentials: { company: unknown[]; departments: { list: unknown[] }[] } | null;
  mission: { text: string | null } | null;
  goals: unknown[] | null;
  chats: { created_by: string }[] | null;
  connectors: unknown[] | null;
  members: unknown[] | null;
  tasks: unknown[] | null;
}

/// The admin steps the company's data shows as done.
export function adminDone(d: AdminData, me: string): Set<string> {
  const done = new Set<string>();
  const c = d.credentials;
  if (c && (c.company.length > 0 || c.departments.some((x) => x.list.length > 0))) done.add("claude");
  if (d.mission?.text?.trim()) done.add("mission");
  if (d.goals?.length) done.add("goals");
  if (d.chats?.some((x) => x.created_by === me)) done.add("chat");
  if (d.connectors?.length) done.add("connector");
  if ((d.members?.length ?? 0) > 1) done.add("invite");
  if (d.tasks?.length) done.add("task");
  return done;
}

/// The tour step a page visit ticks.
export function visitedStep(route: Route): string | null {
  return ({ inbox: "inbox", board: "board", chat: "chat", me: "notify" } as Record<string, string>)[route.view] ?? null;
}

export function nextStep(steps: Step[], done: Set<string>, skipped: string[]): Step | null {
  return steps.find((s) => !done.has(s.id) && !skipped.includes(s.id)) ?? null;
}

/// Every required step done or skipped; open optional ones do not keep the guide open.
export function finished(steps: Step[], done: Set<string>, skipped: string[]): boolean {
  return steps.every((s) => s.optional || done.has(s.id) || skipped.includes(s.id));
}

/// Hypi says hello on the person's first visit until they skip or finish a second step (landing on the
/// Inbox already ticks the tour's first one; after `hyperhq setup` Claude access is usually done).
export function greets(firstVisit: boolean, done: Set<string>, skipped: string[]): boolean {
  return firstVisit && skipped.length === 0 && done.size <= 1;
}

export interface GuideState { closed: boolean; skipped: string[]; seen: string[]; collapsed: boolean }
export const FRESH: GuideState = { closed: false, skipped: [], seen: [], collapsed: false };

// shortcut: browser storage, so a new device shows the tour again; move to a per-member column if that annoys people.
const key = (user: string) => `hyperhq.guide.${user}`;
const changed = () => { if (typeof window !== "undefined") window.dispatchEvent(new Event(GUIDE_EVENT)); };

/// The stored progress, or null when nothing is stored (or storage is blocked).
export function loadGuide(user: string): GuideState | null {
  try {
    const raw = localStorage.getItem(key(user));
    return raw ? { ...FRESH, ...JSON.parse(raw) } : null;
  } catch {
    return null;
  }
}

export function saveGuide(user: string, s: GuideState) {
  try { localStorage.setItem(key(user), JSON.stringify(s)); } catch { /* no storage: progress lasts for this page */ }
  changed();
}

export function markSeen(user: string, step: string) {
  const s = loadGuide(user) ?? FRESH;
  if (!s.seen.includes(step)) saveGuide(user, { ...s, seen: [...s.seen, step] });
}

/// Starts the guide again. Stores a fresh start rather than nothing: with nothing stored, an admin whose
/// setup is complete would be closed automatically.
export function resetGuide(user: string) {
  saveGuide(user, FRESH);
}
