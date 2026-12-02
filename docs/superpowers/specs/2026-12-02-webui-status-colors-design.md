# Web UI: status colours and a bit more contrast

**Why:** the UI is hard to scan. Panes and borders barely stand out from the background (panel on
background 1.06:1, border on background 1.35:1), and status is shown by a small dot only.

**Approaches** (compared as live mockups):

- A – more contrast only: smallest change, adds no colour.
- B – A plus one colour per status: status is visible at a glance, the terminal look stays. **Chosen**,
  with softer contrast than the first mockup.
- C – light theme with proportional type: biggest change, drops the dark-only terminal look.

**Design**

- Softer-than-mockup surfaces, borders and text in `:root`; the two corner glows go away.
- One variable per status (`--st-*`), `cancelled` is grey. Sky stays "live"; `--st-prog` is its softer shade.
- Board: each column and its cards carry the status colour.
- Dashboard: each tile has a fixed colour, whatever its count. The number says whether something is pending.
- Pane headers get a raised background and a violet marker; the current nav entry is filled violet,
  the focused pane gets a violet border and a tinted header.

**Not in scope:** light theme, fonts, layout, views' own markup beyond the board and the dashboard tiles.

**Done:** `pnpm test`, `pnpm typecheck` and `cargo test --workspace` pass; checked by eye: board, dashboard, agents,
costs, settings, a task and the new-task dialog at desktop width; board, dashboard and the menu drawer at phone width.

## Follow-up: grey and white

Chosen after live previews of several accents; layout, fonts and status colours stay. This replaces the violet accent
and the raised pane header described above.

- Neutral dark grey surfaces; white is the accent (the `--vio*` tokens keep their names).
- Panes, board cards, dashboard tiles and text fields are translucent over a faint grey haze; popups, selects and
  sticky bars stay solid.
- Pills for buttons, nav entries and the board filter; a light line on pane tops; a soft white glow on the primary
  button, the current nav entry and the selected card.
- Chips that used the accent turn white with it, such as "in progress" and "in review" on the task page and the
  "high" priority.

**Done:** `pnpm test`, `pnpm typecheck` and `cargo test --workspace` pass; checked by eye: login, dashboard, board,
a task, settings, the new-task dialog, the key help and a toast at desktop width; board, a task and the menu drawer at phone
width. Not checked: guide bubble, text-selection popup, inbox answer buttons, timeline bars (no runs in the test
data), the docs and company segmented controls.
