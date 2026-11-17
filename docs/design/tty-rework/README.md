# Design 2 – tty reworked

One of three designs to choose from: the current tty look, this rework of it, and a completely new one.
This one keeps the terminal identity (prompt, panes, hotkeys, status line, mono accents) and removes the
clutter around it.

## What changed and why

| Before | After | Why |
| --- | --- | --- |
| Every pane is a bright frame with the title cut into the border (`fieldset` + `legend`). | Panes are quiet cards: a soft 1px edge, a small radius, and one header row (marker square + mono title) above a hairline. The page's main pane (`h1`) reads larger; the focused pane gets a violet edge and marker instead of a gradient frame. | Fewer and lighter borders, one consistent pane header, a visible hierarchy between the page title and side panes. The markup is unchanged (the legend is floated into a row), so hotkeys, `[`/`]` and tests still work. |
| All text in mono. | Body text in Inter, mono for the accents: pane headers, nav, buttons, keys, chips, meta lines, timestamps, tables headers, logs, the prompt and the status line. | Long titles, comments and descriptions read faster in a proportional face; the mono accents keep the terminal feel. |
| Dashed separators everywhere. | Solid hairlines in a softer colour (`--line-soft`), more padding in lists and tables. | Readable lists: the rows separate without the noise. |
| The selected list row or card is inverted (filled violet, dark text). | Selected rows are tinted with a violet edge; their text keeps its colours. Board columns are lanes, cards are raised tiles. | Easier to read the selected item; the board scans as columns of cards. |
| Nav column: `+ New task` plus four framed boxes, admin's nine items always open. | One quiet column: small group headings (work, team, company, admin, account), keys 1–9 as keycaps on the right, admin folded unless an admin page is open or System has notices, account at the bottom. | The nav groups by heading instead of by frame and stays short. |
| `+ New task` at the top of the nav column. | `+ New task` in the shell bar, top right, on every page and width. | The one primary action is always in the same place. |
| On the task and chat pages the details column wraps under the full-height thread below ~990px. | From 721px the side column has a fixed width (260–340px) and the thread takes the rest; below 1024px the nav column folds into a drawer (☰ in the shell bar, key `g`). | The task page never hides its details pane at medium widths. Inbox list and detail follow the same rule. |
| Phones: the nav is three rows of side-scrolling links above every page. | Phones: the same drawer as on medium widths; the page starts right under the shell bar. | More room for content; one nav pattern below 1024px. |
| Status line keys as solid violet blocks. | Outlined keycaps. | Lighter; the violet stays for the accent and the selection. |
| Key names spelled out (`enter`, `esc`, `shift+enter`). | Symbols: ↵ ⎋ ⇥ ␣ ⇧ ⌃ (`keyText`, screen readers still get the name). | Shorter and quicker to recognise. |
| No search. | A search field at the top of the nav (`f`, ⌘K or Ctrl+K) jumps to a section, an agent or a task; on narrow screens it opens the drawer. | One way to reach anything without knowing where it lives. |

Tokens: `--panel`, `--raised`, `--sunk` for three surface levels, `--line` / `--line-soft` / `--line2` for edges,
`--vio-line` for the focus edge, `--radius` / `--radius-sm`. The old `--frame` tokens are gone.

## Screenshots

1280px wide unless noted.

| Inbox | Board |
| --- | --- |
| ![Inbox](inbox.png) | ![Board](board.png) |

| Task | Task at 900px (nav in the drawer, details beside the thread) |
| --- | --- |
| ![Task](task.png) | ![Task at 900px](task-900.png) |

| Agents | Chat |
| --- | --- |
| ![Agents](agents.png) | ![Chat](chat.png) |

| Costs | Admin → Settings (admin group unfolded) |
| --- | --- |
| ![Costs](costs.png) | ![Admin settings](admin-settings.png) |

| Phone: inbox | Phone: menu drawer |
| --- | --- |
| <img src="phone-inbox.png" alt="Phone inbox" width="300"> | <img src="phone-menu.png" alt="Phone menu" width="300"> |

## Checked

Every route and popup at 1280px and 375px (scripted horizontal-overflow check plus screenshots); task, chat and
inbox at 768, 900 and 1024px (side column beside the main pane, no overflow).

## Open questions

- `[` / `]` now cycle only the content panes; the nav is no longer made of panes.
- With the admin group open on a short screen (about 800px) the nav column scrolls to reach Account.
- On phones the drawer needs a scroll to reach Log out (44px touch rows).
- `g` opens the menu only below 1024px; above it the nav is always visible.
