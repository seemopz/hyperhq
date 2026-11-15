import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { adminDone, adminLoaded, finished, greets, pollEvery, loadGuide, markSeen, nextStep, resetGuide, saveGuide, STEPS, trackFor, visitedStep, type AdminData } from "./guide";

const full: AdminData = {
  credentials: { company: [{}], departments: [] },
  mission: { text: "Build things" },
  goals: [{}],
  chats: [{ created_by: "me" }],
  connectors: [{}],
  members: [{}, {}],
  tasks: [{}],
};
const none: AdminData = { credentials: null, mission: null, goals: null, chats: null, connectors: null, members: null, tasks: null };

describe("adminDone", () => {
  it("ticks every admin step on a set-up company", () => {
    expect([...adminDone(full, "me")].sort()).toEqual(STEPS.admin.map((s) => s.id).sort());
  });
  it("tolerates missing data", () => {
    expect(adminDone(none, "me").size).toBe(0);
  });
  it("counts a department-only credential", () => {
    expect(adminDone({ ...none, credentials: { company: [], departments: [{ list: [] }, { list: [{}] }] } }, "me").has("claude")).toBe(true);
    expect(adminDone({ ...none, credentials: { company: [], departments: [{ list: [] }] } }, "me").has("claude")).toBe(false);
  });
  it("counts only my own chats", () => {
    expect(adminDone({ ...none, chats: [{ created_by: "other" }] }, "me").has("chat")).toBe(false);
  });
  it("needs a second member to invite", () => {
    expect(adminDone({ ...none, members: [{}] }, "me").has("invite")).toBe(false);
  });
  it("needs a non-blank mission", () => {
    expect(adminDone({ ...none, mission: { text: "  " } }, "me").has("mission")).toBe(false);
    // The API answers {text: null} while no mission is set.
    expect(adminDone({ ...none, mission: { text: null } }, "me").has("mission")).toBe(false);
  });
});

describe("tracks and steps", () => {
  it("gives admins the admin track and everyone else the tour", () => {
    expect(trackFor("admin")).toBe("admin");
    expect(trackFor("member")).toBe("member");
  });
  it("maps visited pages to tour steps", () => {
    expect(visitedStep({ view: "inbox" })).toBe("inbox");
    expect(visitedStep({ view: "board" })).toBe("board");
    expect(visitedStep({ view: "chat", id: "x" })).toBe("chat");
    expect(visitedStep({ view: "me" })).toBe("notify");
    expect(visitedStep({ view: "agents" })).toBeNull();
  });
  it("offers the first step neither done nor skipped", () => {
    expect(nextStep(STEPS.admin, new Set(["claude"]), ["mission"])?.id).toBe("goals");
    expect(nextStep(STEPS.member, new Set(STEPS.member.map((s) => s.id)), [])).toBeNull();
  });
  it("is finished when every required step is done or skipped, optional ones open", () => {
    const required = STEPS.admin.filter((s) => !s.optional).map((s) => s.id);
    expect(finished(STEPS.admin, new Set(required.slice(1)), [required[0]])).toBe(true);
    expect(finished(STEPS.admin, new Set(required.slice(1)), [])).toBe(false);
  });
});

describe("polling", () => {
  it("polls only while it can change what Hypi shows", () => {
    const on = { active: true, pointing: false, fast: false, collapsed: false, all: false };
    expect(pollEvery({ ...on, active: false })).toBe(0);
    expect(pollEvery({ ...on, all: true })).toBe(0);
    expect(pollEvery({ ...on, collapsed: true })).toBe(0);
    expect(pollEvery({ ...on, collapsed: true, pointing: true, fast: true })).toBe(5_000);
    // Real steps (a token, a mission) take longer than the fast minute: keep watching, slower.
    expect(pollEvery({ ...on, collapsed: true, pointing: true })).toBe(15_000);
    expect(pollEvery(on)).toBe(15_000);
  });
  it("decides the first look only on complete data", () => {
    expect(adminLoaded(full)).toBe(true);
    expect(adminLoaded({ ...full, tasks: null })).toBe(false);
  });
});

describe("greets", () => {
  it("says hello on the first visit, also when landing on the Inbox already ticked the first step", () => {
    expect(greets(true, new Set(["inbox"]), [])).toBe(true);
    expect(greets(true, new Set(), [])).toBe(true);
  });
  it("stays quiet on later visits, after a skip or once more than one step is done", () => {
    expect(greets(false, new Set(), [])).toBe(false);
    expect(greets(true, new Set(), ["claude"])).toBe(false);
    expect(greets(true, new Set(["claude", "mission"]), [])).toBe(false);
  });
});

describe("storage", () => {
  let store: Map<string, string>;
  beforeEach(() => {
    store = new Map();
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
    });
    vi.stubGlobal("window", new EventTarget());
  });
  afterEach(() => vi.unstubAllGlobals());

  it("round-trips, marks a step once and resets", () => {
    expect(loadGuide("u")).toBeNull();
    saveGuide("u", { closed: false, skipped: ["mission"], seen: [], collapsed: true });
    expect(loadGuide("u")).toEqual({ closed: false, skipped: ["mission"], seen: [], collapsed: true });
    markSeen("u", "inbox");
    markSeen("u", "inbox");
    expect(loadGuide("u")?.seen).toEqual(["inbox"]);
    resetGuide("u");
    // A restart stores a fresh start: a set-up admin then sees the ticked list instead of an auto-close.
    expect(loadGuide("u")).toEqual({ closed: false, skipped: [], seen: [], collapsed: false });
  });
  it("tells the page about a change", () => {
    const heard = vi.fn();
    window.addEventListener("hyperhq:guide", heard);
    markSeen("u", "board");
    expect(heard).toHaveBeenCalledOnce();
  });
  it("keeps progress for the page when storage is blocked", () => {
    vi.stubGlobal("localStorage", { getItem: () => { throw new Error("blocked"); }, setItem: () => { throw new Error("blocked"); }, removeItem: () => { throw new Error("blocked"); } });
    saveGuide("blocked", { closed: true, skipped: [], seen: [], collapsed: false });
    expect(loadGuide("blocked")?.closed).toBe(true);
  });
  it("load falls back without storage", () => {
    vi.stubGlobal("localStorage", { getItem: () => { throw new Error("blocked"); }, setItem: () => { throw new Error("blocked"); }, removeItem: () => { throw new Error("blocked"); } });
    expect(loadGuide("nobody")).toBeNull();
    expect(() => saveGuide("u", { closed: true, skipped: [], seen: [], collapsed: false })).not.toThrow();
    expect(() => resetGuide("u")).not.toThrow();
  });
});
