# Design 3: fresh

A calm work app in the spirit of Linear, Height or Things, as the third option next to the
terminal look (`feat/tty-design` and its rework). Branch `feat/design-fresh`, for review only.

## What changes

- **Frame.** A left sidebar with the groups Work, Team, Company and Admin (Admin folds away so the
  sidebar fits a laptop screen; it opens by itself on admin pages), the live line (running runs,
  agents, tokens this month) and the account at the bottom. A top bar with search, the team's
  avatars (a dot for working or paused), a `?` button for the keyboard help and the primary
  **New task** action. The terminal prompt line and the status line are gone.
- **Cards instead of panes.** `Pane` renders a `<section>` with a heading instead of a
  `fieldset`/`legend` frame; soft borders, a small shadow, 12 px radius, clear spacing.
  Rows are split by hairlines, not dashes; the selected row is tinted, not filled.
- **Type.** Inter (already in `web/public/fonts`) for everything people read; JetBrains Mono only
  for code, commands, run logs and the org tree guides. No new fonts or services.
- **Light and dark.** Both follow `prefers-color-scheme`. All colours, radii, shadows and the
  two font stacks are variables in `web/src/styles.css` `:root` (the dark values in the
  `@media (prefers-color-scheme: dark)` block).
- **Task page.** The title, status chips and description head a conversation card; the thread
  reads top down like a document (avatar, name, time, text; your own messages tinted), events are
  quiet lines, and the composer is a rounded box at the bottom. Details, links, results and runs sit
  in a sticky side column. Chats keep the messenger order (newest at the bottom).
- **Board.** Columns are soft lanes with task cards; drag and the h/j/k/l, H/L keys work as before.
- **Login.** A plain card with username and password replaces the animated terminal; the
  "session ended" popup uses the same form.
- **Search.** The top bar searches sections, agents and task titles on the client and jumps there
  (arrow keys and Enter, or click). Keys: `f` or Cmd/Ctrl+K.
- **Hotkeys.** All keys still work. They show as small key caps on the buttons (Edit `e`,
  New agent `n`, Allow `a`, …) and on the sidebar items when hovered, and in full under `?`.
  Key caps hide on touch screens.
- **Bars.** Budget bars are thin CSS meters instead of block characters.
- **Phones (≤ 720 px).** The sidebar becomes a drawer behind the menu button (which carries the
  inbox count; it closes on navigation, on the scrim and on Esc); the search fills the top bar,
  New task shrinks to `+`, touch targets stay 44 px.

## Screenshots

| | |
|---|---|
| Inbox (light) ![inbox](inbox-light.jpg) | Board (light) ![board](board-light.jpg) |
| Task (light) ![task](task-light.jpg) | Agents (dark) ![agents](agents-dark.jpg) |
| Chat (dark) ![chat](chat-dark.jpg) | Admin → Settings (dark) ![settings](admin-settings-dark.jpg) |
| Phone: task ![phone task](phone-task.jpg) | Phone: menu ![phone menu](phone-menu.jpg) |

Taken from the dev stack with the fake CLI (`scripts/dev-stack.sh`) at 1280 × 800 and 375 × 812.

## Open questions

- No in-app design switch: the Settings popup names the design, but picking between tty and fresh
  is a branch choice for now.
- Search covers sections, agents and task titles; documents and notes are not in it yet, and it
  loads all tasks on focus (fine for hundreds, not for many thousands).
- People still get an initial in a circle; agents keep their pixel bots.
