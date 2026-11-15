# Onboarding guide in the web UI ("Hypi")

Status: draft for approval · 2026-11-15 · branch `feat/onboarding-guide` (on top of `feat/simpler-admin-menu`, PR #48)

## Why

HyperHQ has many pages, and a new admin does not know where to start or which things matter first. A new
member does not know where work shows up. The user wants HyperHQ to be easier to understand. `hyperhq setup`
(CLI, `crates/hyperhq/src/setup.rs`) already creates the company, the first admin, Claude access and a
starter agent; the web guide picks up from there and teaches the real UI instead of hiding it.

## What it is

A small animated pixel mascot, **Hypi**, drawn with the same pixel-bot renderer as the agent avatars
(`web/src/bot.ts`, through `Avatar` in `web/src/views/common.tsx`). It sits in the bottom-right corner as a
companion that stays across pages, talks in a speech bubble and walks the person through a short checklist.

It is **scripted**: fixed texts, no LLM, no tokens, no Claude access needed, no secrets pass through a model.
It is not a HyperHQ agent and does not appear in the agent list or the team bar.

```
┌────────────────────────────────────┐
│ [bot]  Hypi · step 2 of 7      [–] │
│        "Give your company a        │
│         mission – every agent      │
│         reads it."                 │
│  [Show me]  [Skip step]  [Later]   │
│  ✓ Claude access  ○ Mission  ○ …   │
└────────────────────────────────────┘
```

## Goals

- Two tracks:
  - **Admin track** (company role `admin`): set up the first things, each step ticked off automatically
    from existing company data.
  - **Member tour** (role `member`, also leads): a short tour of where work happens, ticked off by visiting.
- "Show me" opens the real page and makes the thing to use glow (pulsing outline); the page stays usable.
- Skippable at any time, restartable from the help popup (`?`).
- Works on a fresh company and does not bother existing users whose setup is complete.

## Non-goals

- No guide agent in the chat, no new MCP tools, no changes to chat permissions.
- No backend change: no migration, no new route.
- No forms of its own: every step uses the existing page and form.
- No spotlight overlay, no arrows, no tour library.

## Anti-goals (failure even if it works)

- Undoing the simplified admin menu of PR #48 (four items with tabs) or adding nav items for the guide.
- Blocking the page or trapping focus: the guide is never a modal and does not close on outside clicks.
- Nagging: once skipped or finished it stays away until the person brings it back.

## Steps

### Admin track (in this order)

| # | Step | Done when (existing route, polled) | "Show me" goes to | Glow target |
|---|------|------------------------------------|-------------------|-------------|
| 1 | Claude access | `GET /credentials` has an entry in `company.list` or any department's `list` | Admin → Claude access (`#/admin/claude`) | the button that opens the add-credential dialog |
| 2 | Mission | `GET /mission` has a non-empty text | Mission & goals (`#/company/mission`) | the mission's Edit button |
| 3 | Goals | `GET /goals` has at least one goal | Mission & goals | the new-goal form (or the button that opens it) |
| 4 | Chat with an agent | `GET /chats` has a chat with `created_by` = me | Agents (`#/team/agents`) | the agent list |
| 5 | First connector (optional) | `GET /connectors` has at least one | Admin → Integrations (`#/admin/connectors`) | the button that opens the new-connector dialog (presets, GitHub first) |
| 6 | Invite a person (optional) | `GET /members` has more than one member | People (`#/team/people`) | the button that opens the add-member dialog |
| 7 | First task | `GET /tasks` has at least one task | Board, and opens nothing | the "+ New task" button |

- After `hyperhq setup`, step 1 is usually done already and shows as ticked.
- Optional steps (5, 6) do not keep the guide open. A skipped step counts as done for closing the track, so "All set" comes once every required step is done or skipped.
- "Show me" glows the button that opens a dialog or editor; it does not open dialogs itself (no open-on-request hooks in the pages).
- Step 6: only the Owner adds people (`web/src/views/company/Members.tsx`). For an admin who is not the Owner, Hypi says to ask the Owner and offers only "Skip step".
- Step 1 also counts a department credential. An instance that runs on the CLI's own login (no credential) shows it open until skipped.
- When every required step is done, Hypi says so once ("All set"), then the guide closes for good on
  "Close".
- An existing admin whose required steps are all done never sees the guide.

### Member tour (in this order)

"Show me" in the member tour does not navigate: it makes the nav link (or "+ New task") glow, so people learn the menu (decided while planning).

| # | Step | Done when (route visited) | Glow target |
|---|------|---------------------------|-------------|
| 1 | Inbox: what waits for you | `#/inbox` | the Inbox nav link |
| 2 | Board: all tasks | `#/board` | the Board nav link |
| 3 | Chat with an agent | a `#/team/chats/<id>` page | the Agents nav link |
| 4 | Your own task | the "+ New task" dialog was opened | the "+ New task" button |
| 5 | Notifications | `#/me` | the Notifications nav link |

Admins get only the admin track, which covers chat and tasks too.

Existing members see the tour once after the deploy too (the user's decision): one click on "Close guide" ends it, and there is no check against their past activity.

## Behaviour

- The guide shows only once the shell is `ready` (the person is a member of the company). It shows nothing on
  the no-company, not-member and unreachable screens.
- Buttons:
  - **Show me** navigates and glows.
  - **Skip step** marks one step as skipped.
  - **Later** collapses the guide to just the bot; a click on the bot opens it again.
  - **Close guide** (in the bubble's footer) dismisses the whole track.
- **Restart:** the help popup (`?`) gets a "Show the guide again" button. It clears the stored state for this
  person and track and opens the guide.
- **Animation:**
  - Hypi uses the bot state `running` (lively) for about 1.5 s whenever a new line appears, then `idle`.
  - It is 64 px, so it moves; `BotAvatar` already stays still under `prefers-reduced-motion`.
  - The glow uses a CSS animation that falls back to a static outline under reduced motion.
- **Glow:**
  - Targets carry a `data-guide="<step id>"` attribute.
  - After "Show me", the guide adds the class `guide-glow` to the matching element once it exists. Pages load
    their data, so it retries for a few seconds and scrolls the element into view.
  - The glow ends on the first click or focus inside the element, or after about 8 s.
- **Accessibility:**
  - The bubble is a `complementary` landmark labelled "Getting started".
  - New lines are announced through `aria-live="polite"`.
  - All buttons are reachable by keyboard.
  - It takes no global hotkey of its own.
- **Show me shrinks Hypi** (decided in the dev stack: the open bubble covered the next target). Hypi comes back
  by itself once a step ticks; a click on the robot always opens it.
- **Polling** (`pollEvery` in `web/src/guide.ts`):
  - The admin checks run on open, on route change and when Hypi is opened, then every 15 s.
  - After "Show me" they run every 5 s for a minute, then every 15 s, and stop after 15 minutes.
  - They do not run while Hypi is shrunk by "Later", closed, or once every required step is done.
- **First look:** an admin with nothing stored is closed for good only when all seven checks answered and
  every required step is done. A failed check never hides Hypi; it only counts that step as not done.

## Storage

Browser `localStorage`, key `hyperhq.guide.<user id>`, value JSON
`{ track, closed: bool, skipped: [step ids], seen: [step ids], collapsed: bool }`.

- `seen` is used for the member tour only.
- The admin track's progress always comes from the server data.
- Every read and write is wrapped in try/catch; without storage the guide still works for the page's lifetime.

shortcut: browser storage, so a new device or browser shows the member tour again; move it to a per-member
column if that annoys people.

## Approaches considered

1. **Scripted mascot companion (chosen).** Frontend only; reuses the pages, forms and pixel bot. Free to run,
   works before Claude access exists, and keeps secrets out of any model.
2. **Real guide agent in the chat.** It needs Claude access before it can say anything. It needs new write
   tools for chats, which today are read-only by design (`CHAT_TOOLS` in `crates/hyperhq/src/worker/mcp.rs`).
   It costs tokens, and tokens like a GitHub PAT would pass through the model. Rejected.
3. **A separate "Getting started" page with embedded forms.** Simpler, but the person never learns where things
   live. Rejected by the user in favour of the corner companion.

Pointing:

- **Glow on the target (chosen).**
- Spotlight overlay: rejected, because it blocks the page and fights with modals and scrolling.
- No pointing: rejected as too little help.

## Code shape (builder's call within this)

- **`web/src/guide.ts`:** pure logic, tested in vitest:
  - step lists per track
  - `track(role)`
  - the admin done-checks as a function of the fetched data
  - next open step
  - storage read and write
- **`web/src/views/Guide.tsx`:** the component.
  - It is mounted once in `Shell` (`web/src/App.tsx`), next to the toast and the popups.
  - It gets `role`, `user.id`, the route and `ready`.
- **Hooks into existing code:**
  - `Shell` reports an opened "+ New task" dialog to the guide.
  - `Help` gets the restart button.
  - Targets get `data-guide` attributes.
- **CSS:**
  - New rules go in `web/src/styles.css`, or a `Guide.css` like the other views.
  - Colours, radii and fonts come only from the `:root` variables, as `CLAUDE.md` requires.
- **Mascot look:** a fixed seed in `guide.ts`, picked in the dev stack so Hypi looks friendly and distinct from
  the seeded `helper`.
- **Texts:** English, short, one or two sentences per step, plus one hello line and one done line per track.

## Done

- `cargo test --workspace` and `pnpm test` pass.
- `cargo fmt --all --check` and clippy are clean.
- The new pure logic has unit tests.
- Both tracks have been clicked through in the dev stack (`sh scripts/dev-stack.sh`): the admin as
  `dev@example.org`, plus one member added for the tour.
- `docs/manual.md` describes the guide, how to skip it and how to restart it.
