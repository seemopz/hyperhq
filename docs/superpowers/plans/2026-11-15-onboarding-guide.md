# Onboarding Guide Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A scripted, animated pixel mascot "Hypi" in the bottom-right corner that walks admins through the first setup and members through a short tour.

**Architecture:** Frontend only.
- Pure logic (steps, done checks, browser storage) lives in `web/src/guide.ts`.
- One component, `web/src/views/Guide.tsx`, is mounted in `Shell`.
- Targets on existing pages carry `data-guide="<id>"`; "Show me" navigates and adds a pulsing `guide-glow` class.
- The admin progress comes from existing GET routes. The member progress comes from route visits, stored in `localStorage`.

**Tech Stack:** React 19, TypeScript, vitest. The mascot is drawn by the `Avatar` / `bot.ts` renderer.

**Spec:** `docs/superpowers/specs/2026-11-15-onboarding-guide-design.md`

## Global Constraints

- No backend change, no new nav item, no modal: the guide never traps focus and never closes on outside clicks.
- Colours, fonts and radii come only from the CSS variables in `web/src/styles.css` `:root`.
- UI copy is English, one or two sentences per step.
- Storage key `hyperhq.guide.<user id>`. Every read and write is wrapped in try/catch.
- Admin polling runs at most every 15 s, and only while the guide is expanded.
- Under `prefers-reduced-motion` the glow is a static outline. The existing global rule in `styles.css:351` already stops animations.
- Done = `cargo test --workspace` and `pnpm test` pass. `cargo fmt --all --check` and clippy are clean.

## Review Focus

- **No storage** (private mode or throwing `localStorage`): the guide works for the page's lifetime. Tested in Task 1 (`load falls back without storage`).
- **A glow target that never appears** (no agent; non-Owner admin without "Add person"): no error, no endless retry. Retrying stops after about 4 s. Task 2 checks it by hand.
- **A failed admin data request** (for example, a 403): that step counts as not done, and the guide still renders. Tested in Task 1 (`adminDone tolerates missing data`).
- **An existing admin with everything set up:** never sees the guide. Task 2 checks it by hand in the dev stack.
- **A member route visit while the guide is collapsed or closed:** it still counts. Tested in Task 1 (`visitedStep`).

---

### Task 1: Guide logic (`guide.ts`)

**Files:**
- Create: `web/src/guide.ts`
- Test: `web/src/guide.test.ts`

**Interfaces (produces):**
```ts
export type Track = "admin" | "member";
export interface Step { id: string; title: string; say: string; optional?: boolean; go?: Route | "agent"; glow: string }
export const GUIDE_SEED: string;              // the mascot's bot seed
export const GUIDE_EVENT = "hyperhq:guide";    // window event after any stored change
export const STEPS: Record<Track, Step[]>;
export function trackFor(role: string): Track; // "admin" → admin, else member
export interface AdminData {
  credentials: { company: unknown[]; departments: { list: unknown[] }[] } | null;
  mission: { text: string } | null; goals: unknown[] | null; chats: { created_by: string }[] | null;
  connectors: unknown[] | null; members: unknown[] | null; tasks: unknown[] | null;
}
export function adminDone(d: AdminData, me: string): Set<string>;
export function visitedStep(route: Route): string | null;
export interface GuideState { closed: boolean; skipped: string[]; seen: string[]; collapsed: boolean }
export function loadGuide(user: string): GuideState | null;   // null: nothing stored yet
export function saveGuide(user: string, s: GuideState): void; // dispatches GUIDE_EVENT
export function markSeen(user: string, step: string): void;
export function resetGuide(user: string): void;               // removes the key, dispatches GUIDE_EVENT
export function nextStep(steps: Step[], done: Set<string>, skipped: string[]): Step | null;
export function finished(steps: Step[], done: Set<string>, skipped: string[]): boolean;
```

**Step ids and targets:**

| Track | id | optional | go | glow |
|-------|----|----------|----|------|
| admin | `claude` | | `{view:"admin",section:"claude"}` | `add-credential` |
| admin | `mission` | | `{view:"mission"}` | `mission-edit` |
| admin | `goals` | | `{view:"mission"}` | `goal-new` |
| admin | `chat` | | `"agent"` (the first agent's page) | `agent-chat` |
| admin | `connector` | yes | `{view:"admin",section:"connectors"}` | `new-connector` |
| admin | `invite` | yes | `{view:"people"}` | `add-person` |
| admin | `task` | | none | `new-task` |
| member | `inbox` | | none | `nav-inbox` |
| member | `board` | | none | `nav-board` |
| member | `chat` | | none | `nav-agents` |
| member | `task` | | none | `new-task` |
| member | `notify` | | none | `nav-me` |

Plan decision: the member tour glows the nav link instead of navigating, because it teaches the nav. This deviates from the spec's "glow target" column for the member tour; the spec is updated in Task 3.

- [ ] **Step 1: Write the failing tests** in `web/src/guide.test.ts`:
  - `adminDone` with a full fixture returns all 7 ids.
  - `adminDone` with every field `null` returns an empty set (`adminDone tolerates missing data`).
  - The `claude` step counts a department-only credential (`company: [], departments: [{list:[{}]}]`).
  - The `chat` step counts only chats with `created_by === me`.
  - The `invite` step needs `members.length > 1`.
  - The `mission` step needs a non-blank `text` (`"  "` counts as not done).
  - `visitedStep({view:"inbox"}) === "inbox"`, `{view:"board"}` → `"board"`, `{view:"chat",id:"x"}` → `"chat"`, `{view:"me"}` → `"notify"`, and `{view:"agents"}` → `null`.
  - `nextStep` skips done and skipped steps. `finished` is true when every non-optional step is done or skipped, even with the optional ones open.
  - `load falls back without storage`: with `localStorage.getItem` throwing (via `vi.stubGlobal`), `loadGuide` returns `null` and `saveGuide` does not throw.
  - `saveGuide` → `loadGuide` round-trips. `markSeen` adds the id once. `resetGuide` makes `loadGuide` return `null`.
  - The vitest environment may lack `localStorage`/`window`. Stub both with `vi.stubGlobal` in the test.

- [ ] **Step 2:** `cd web && pnpm test -- guide`. Expected: FAIL (the module does not exist).

- [ ] **Step 3: Implement `guide.ts`.**
  - `loadGuide` parses JSON and fills missing fields with defaults.
  - The writes dispatch `new Event(GUIDE_EVENT)` on `window` when `window` exists.

- [ ] **Step 4:** `cd web && pnpm test -- guide`. Expected: PASS.

- [ ] **Step 5:** Commit `feat(web): onboarding guide steps and progress`.

### Task 2: The mascot component and hooks into the shell

**Files:**
- Create: `web/src/views/Guide.tsx`, `web/src/views/Guide.css`
- Modify:
  - `web/src/App.tsx`: mount it, `data-guide` on the nav links and on "+ New task", `markSeen(user.id,"task")` in `newTask`, and a restart button in `Help`.
  - `web/src/views/company/Credentials.tsx:89`: `data-guide="add-credential"`.
  - `web/src/views/company/Basics.tsx:35`: `data-guide="mission-edit"`.
  - `web/src/views/company/Basics.tsx:93`: `data-guide="goal-new"` on the form.
  - `web/src/views/Agents.tsx:520`: `data-guide="agent-chat"`.
  - `web/src/views/company/Connectors.tsx:62`: `data-guide="new-connector"`.
  - `web/src/views/company/Members.tsx:43`: `data-guide="add-person"`.

**Interfaces:**
- Consumes everything from Task 1.
- Produces `export function Guide({ user, role, route }: { user: User; role: string; route: Route })`.
- Nav link ids: `nav-<itemId>`, for example `nav-inbox`, `nav-board`, `nav-agents`. The Notifications link gets `nav-me`.

- [ ] **Step 1: Write `Guide.tsx`.**
  - **State:** `loadGuide(user.id)`, re-read on `GUIDE_EVENT`.
  - **Member track:** `useEffect` on `route` calls `markSeen` for `visitedStep(route)`.
  - **Admin track:** `usePoll` every 15 s fetches the seven routes with `.catch(() => null)` each and feeds `adminDone`. It runs only while the guide is expanded and the track is admin; otherwise it returns `null`.
  - **First data load:** if nothing is stored yet and `finished` is true, save `{closed:true}` and render nothing. This covers existing admins.
  - **Render:**
    - an `<aside aria-label="Getting started">` fixed bottom-right
    - `Avatar name="Hypi" agent bot={{avatar: GUIDE_SEED, role: null, paused: false}} size={64} status={talking ? "running" : "idle"}`
    - the title `Hypi · step n of N`
    - the line in a `<p aria-live="polite">`
    - the buttons: Show me (hidden when the glow target is `add-person` and the user is not an instance admin; the line then says to ask the Owner), Skip step, Later
    - a checklist of the steps (✓ done, – skipped, ○ open)
    - a "Close guide" link button
    - when finished, the done line and a Close button
  - **Collapsed:** only the bot, as a button labelled "Open the guide".
  - **`talking`:** true for 1500 ms after the line changes.

- [ ] **Step 2: Glow helper** in `Guide.tsx`, `glow(id: string)`.
  - Every 200 ms, up to 20 tries, look for `[data-guide="<id>"]`.
  - When found: add `guide-glow`, `scrollIntoView({block:"center"})`, and remove the class on the first `pointerdown`/`focusin` inside the element or after 8 s.
  - "Show me" sets `location.hash = href(go)` first (for `"agent"`: the first agent from `useShell().agents`; with none, `#/team/agents`).

- [ ] **Step 3: CSS** in `Guide.css`.
  - Fixed position above the status line (`bottom: calc(var(--status-h) + 12px)`), with `var(--panel)`, `var(--line)` and `var(--vio)`.
  - `.guide-glow` gets an outline in `var(--vio)` and a keyframe pulse on `box-shadow` using `var(--glow-a)`.
  - At narrow width (< 640 px) it is full width minus the gutters.

- [ ] **Step 4: Shell hooks.**
  - Mount `<Guide>` in `Shell` only when `ready`.
  - Add the `data-guide` attributes listed above.
  - In `Help`, add `<Button onClick={() => { resetGuide(user.id); close(); }}>Show the guide again</Button>`. `Help` gets a `user` prop.

- [ ] **Step 5:** `cd web && pnpm typecheck && pnpm test`. Expected: PASS.

- [ ] **Step 6: Click through in the dev stack.**
  - Build: `cargo build --workspace && (cd web && pnpm build) && sh scripts/dev-stack.sh`. Log in as `dev@example.org`.
  - The admin track shows. Every "Show me" lands on its page and glows its target. Mission, goal, chat, connector, task and member each tick their step.
  - "Later" collapses the guide. "Close guide" hides it. `?` → "Show the guide again" brings it back.
  - Then add a member login and log in as that member: the tour shows, and visiting the pages ticks the steps.
  - Pick `GUIDE_SEED` here so that Hypi looks distinct from `helper`.

- [ ] **Step 7:** Commit `feat(web): Hypi, the onboarding guide`.

### Task 3: Docs and final checks

**Files:**
- Modify: `docs/manual.md`, the getting-started part. Cover:
  - what Hypi does
  - both tracks
  - Show me, Skip, Later and Close
  - the restart from `?`
  - that the progress is per browser
- Modify: `docs/superpowers/specs/2026-11-15-onboarding-guide-design.md`, the member tour's glow column (nav links).

- [ ] **Step 1:** Write the manual section and the spec fix.
- [ ] **Step 2:** `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`. Expected: all clean and passing.
- [ ] **Step 3:** `cd web && pnpm test && pnpm build`. Expected: PASS.
- [ ] **Step 4:** Commit `docs(manual): describe the onboarding guide`.
