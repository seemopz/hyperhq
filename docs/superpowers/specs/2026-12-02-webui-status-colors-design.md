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
