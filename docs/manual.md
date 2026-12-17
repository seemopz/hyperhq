# HyperHQ user manual

HyperHQ is a workplace where people and AI agents work on tasks together. Each agent is the `claude` CLI, run in a sandbox. One HyperHQ instance is one company. You work in it through a web UI.

This manual is for three kinds of readers:

- **Members** who create tasks, answer agents and review their work.
- **Company admins** who set up agents, projects and settings.
- **The Owner** who runs the instance and creates logins.

Installing, updating and backing up HyperHQ is not covered here. See [ops/README.md](../ops/README.md) and, for moving from Paperclip, [ops/CUTOVER.md](../ops/CUTOVER.md).

Names in **bold** are the exact labels of views and buttons in the UI.

---

## 1. Concepts

| Concept | What it is |
|---|---|
| **Company** | The organisation this instance runs. It has its own database, agents, secrets, settings and budgets. An instance has exactly one company; a second company is a second instance. |
| **Project** | A workspace inside a company. It can have a git repository or a server folder, its own connectors and its own rights. Tasks and documents can belong to a project or to the whole company. |
| **Mission** | One text per company: why the company exists. Agents get it with every task. |
| **Goal** | Something the company wants to reach. Goals can sit under other goals. Tasks can point to a goal. Agents get the mission and the goal chain as their "why". |
| **Task** | The unit of work. It has a title, description, status, one assignee (an agent or a person), a thread of comments, result files, attached documents, dependencies and sub-tasks. |
| **Agent** | A defined `claude` worker: prompt, model, effort, rights, secrets, connectors, skills and budget. It is written as an `AGENT.md` file. |
| **Personal agent** | An agent that belongs to one person. People create them from approved templates. Only that person (or an admin) can give it work. |
| **Run** | One execution of the `claude` CLI for one agent on one task or chat. Every wake starts a run. |
| **Chat** | A live conversation with one agent. It can be turned into a task. |
| **Inbox** | "Waiting for you": questions, approvals, plans, mail drafts and notices. |
| **Routine** | Recurring work. Each firing creates a task. |

### Task statuses

The list is fixed. Labels are free-form on top.

| Status | Meaning |
|---|---|
| `open` | Not started. Moving a task back to `open` wakes its agent. |
| `in_progress` | Being worked on. A run sets this when it starts. |
| `in_review` | Finished by an agent, waiting for a reviewer (see [Review gates](#6-reviews-and-approvals)). Also where a task lands when its agent ended two runs in a row without setting a status (after the first, the agent is woken once more to finish). |
| `blocked` | Waiting for a person: a question, an approval, a failing run or a cancelled dependency. |
| `done` | Finished. Running runs stop. |
| `cancelled` | Dropped. Running runs stop. Tasks that depend on it become `blocked`. |

### Roles and rights

Every person has one role in the company.

| Role | Can do |
|---|---|
| **member** | Read tasks, runs, agents, documents and costs, plus: create and edit tasks, comment, assign work, decide approvals, plans and mail drafts, stop runs, write documents, chat with agents, run routines by hand, create personal agents (when allowed). |
| **admin** | Everything. Also: agents, skills, settings, members, departments, projects, goals, mission, routines, connectors, gates, secrets, service keys, budgets, Nextcloud mirror, audit log. |

Reading is open: everyone in the company sees every department, project, task, run, document and the costs. Only three things are personal: inbox items addressed to you (nobody else sees them, admins included), your chats (you and admins) and your [notes](#notes) (you, and whoever you share one with; not admins, never agents). Someone who is not in the company sees nothing.

A **department lead** additionally manages their department's projects, routines and people, and triages its inbox. See [Departments](#departments).

The **Owner** (the login that runs the instance) is an admin of the company. In the UI, only the Owner creates logins, adds people to the company and resets passwords. The member list shows the Owner with the badge **owner**.

**Project rights** override the company role inside one project, up or down. Company admins always keep full rights.

| Project right | Inside that project |
|---|---|
| **read** | Read only: no changes in this project. Reading itself is open to everyone in the company. |
| **write** | Create and change tasks, comment, decide approvals, write documents. |
| **manage** | As write, plus: rename the project, edit its description, set rights, override project settings, let held tasks through. |

Without an entry, the company role applies. Changing a repository, folder or connectors of a project always needs a company admin.

**Agent rights** are the `may_*` switches in an agent's `AGENT.md`. See [Rights](#rights-may_).

### Navigation and keys

The left column has up to four blocks. Admins see all four, members the first three.

| Block | Entries (key) | URL |
|---|---|---|
| **work** | **Dashboard** (`d`), **Inbox** (`1`), **Board** (`2`), **Projects** (`3`), **Docs** (`4`), **Notes** (`5`) | `#/dashboard`, `#/inbox`, `#/board`, `#/projects`, `#/docs`, `#/notes` |
| **team** | **Departments** (`6`), **Agents** (`7`), **People** (`8`) | `#/team/departments`, `#/team/agents`, `#/team/people` |
| **company** | **Mission & goals** (`9`), **Costs** | `#/company/mission`, `#/company/costs` |
| **admin** | **Settings**, **Claude access**, **Integrations** (tabs: Connectors, Secrets & keys, Approval gates, Nextcloud mirror) and **System** (tabs: Instance for the Owner only, Audit log) | `#/admin/<section>`, e.g. `#/admin/secrets` |

Single pages: `#/tasks/<id>`, `#/docs/<id>`, `#/notes/<id>`, `#/team/departments/<id>`, `#/team/agents/<id>`, `#/team/chats/<id>`. Routines are on each department's page. Your notifications are under `0` (`#/me`). `q` logs out, `[` and `]` move between panes, `?` lists the keys of the page.

If the Board or Docs are switched off, their links disappear. Until the Owner has set up the company, the page says so and only your notifications work.

After the server is updated, the status line at the bottom shows **reload · new version available**. Send or save what you are writing, then click it to load the new version. The page does not reload by itself.

### Dashboard

**Dashboard** (`d`) shows the company at a glance and refreshes every 10 seconds. It shows only what you may see elsewhere.

- Five tiles: **running** runs (and how many are queued), **waiting for people** (the cards of your [Inbox](#3-inbox) that need someone, oldest first), **failed or stuck** (failed runs, plus `blocked` tasks the inbox says nothing about, e.g. after a cancelled dependency or a stopped run, and how many unfinished tasks wait on the failed ones), **done today** and **tokens this month** (share of the company budget if one is set, with the estimated cost). Each tile opens its page.
- **needs attention**: those cards, the failed runs, the stuck tasks and every budget at 80 % or more, newest first. A failed run's row says how many unfinished tasks wait on its task ("blocks 2 more tasks"). **answer** and **open run** open the task, **review** opens the Inbox, where you decide.
- **budgets**: every budget of this month as a bar; see [Budgets](#budgets).
- **running now**: the running runs with their tokens so far and last tool call (e.g. `last: Bash(df -h)`), then the queue in start order, with why a run waits (the agent's current run, a retry time, a paused agent). A run of someone else's chat shows only as "a chat", without tokens or tool.
- **recent**: the newest entries of the [audit log](#audit-log). Admins only, as the log itself.
- **timeline** (`t` jumps there): one lane per agent and per person for **today**, **7 d** or **30 d**. Runs are bars: purple done, blue running, hatched orange waiting for a person (from the run that asked until the answer wakes the agent, the task leaves `blocked`, or now), red failed, grey ended otherwise (stopped, interrupted, rate-limited). A ◆ on a person's lane is a decision: an allowed or denied tool, an approved or rejected plan, a sent or discarded mail, an agent change, an answer to a question, an allowed or refused gate request, a delivery passed on or held back after review. Gate requests decided at the gate itself have no ◆: HyperHQ does not know who decided them. A blue line marks now. Clicking a bar opens the task with that run's protocol (`#/tasks/<id>/runs/<run>`), a chat bar opens the chat; a ◆ opens its task. On a phone the lanes scroll sideways inside the pane.

Keys on the dashboard: `j`/`k` move through **needs attention**, `enter` opens the row, `a` presses its button (answer, open run, review, assign).

Like the Inbox, cards and tasks count for your departments only; if you are in no department, for all. "Done today" counts tasks set to `done` whose last change was today.

### Search

The search field at the top of the left column (`f`, or ⌘K / Ctrl+K) finds:

- **sections, agents and tasks** by title, as you type (any part of a word);
- below them, grouped: **tasks** (title and description), **comments**, **documents** (title and text) and **result files** (file names), from a company-wide full-text index.

The full-text groups match whole words from their start: `cert` finds "certificate", but `tificate` does not. Every word you type must appear; case and accents are ignored. Each group shows at most 5 hits, best first, with the matching passage. A comment or result file opens its task. `↑`/`↓` move through all groups, `enter` opens the hit, `esc` clears the field.

You only find what you may read: someone who is not in the company finds nothing (see [Roles and rights](#roles-and-rights)). Notes, chats and inbox items are not searched.

---

## 2. Signing in

### Log in

1. Open HyperHQ in your browser.
2. Enter your **Username** and **Password**.
3. Click **Log in**.

You land in the **Inbox**.

There is no self sign-up. The Owner creates your login (see [Members](#members)), or you sign in through LDAP.

Five wrong passwords within 15 minutes block further tries for that account for a while. Different spellings of your name count as one.

### Getting started with Hypi

**Hypi** is a small pixel robot in the bottom-right corner that shows you around. It is a scripted guide, not an agent. It costs no tokens and works before Claude access is set up.

What Hypi offers depends on your role:

- **Company admins** get the setup steps. Each step ticks itself off once the thing exists in the company:
  1. **Claude access**: a credential for the company or for a department.
  2. **Mission**: a mission text.
  3. **Goals**: a first goal.
  4. **Chat with an agent**: a chat you started.
  5. **A first connector** (optional).
  6. **Invite a person** (optional). Only the Owner adds people, so other admins skip this step.
  7. **A first task**.
- **Everyone else** gets a short tour: **Inbox**, **Board**, a chat with an agent, **+ New task** and **Notifications**. A step ticks off when you have opened that page.

The buttons in Hypi's bubble:

- **Show me** opens the right page and makes the button or field to use glow. Hypi shrinks out of the way meanwhile and comes back once the step is done.
- **Skip step** moves on.
- **Later** (or **–**) shrinks Hypi to the robot. Click the robot to open the guide again.
- **Close guide** hides Hypi.
- Each line in the checklist is a button too: it shows you that step again.

Once every required step is done or skipped, Hypi says so; **Close** ends the guide. An admin whose company is already set up never sees it.

To bring Hypi back, press **?** and click **Show the guide again**.

Your progress is kept in this browser only. On another device or browser, the tour starts again.

### Sign in with LDAP

If the owner configured LDAP, enter your LDAP uid as the username and your LDAP password.

- Your account is created at your first sign-in. Your username, e-mail and full name are refreshed from the directory at every sign-in. If your uid is unusable as a username (for example it starts with a digit), HyperHQ derives one and you still sign in with your uid. If that derived name is already taken, you get it with `-2` appended; you still sign in with your uid (the `-2` name works too). If your uid later changes in LDAP to a name another account already has, you keep your old username and sign in with that.
- A local account with the same username as your uid wins: while a local `admin` exists, the directory's own `admin` cannot sign in.
- Your LDAP groups set your role in the company (when the instance maps groups; otherwise an admin adds you by hand). They are applied at every sign-in, so a role change made in the UI is overwritten at your next sign-in.
- An LDAP session lasts 12 hours and is not extended. Change your LDAP password in LDAP, not in HyperHQ.
- An existing local account keeps its history only after the Owner links it to the directory. There is no button for this; see [ops/README.md](../ops/README.md#ldap).

### Sessions

- A local session lasts 30 days and is extended while you use it.
- **Log out** (top right) ends it.
- If your session ends while you work, a login box opens over the page. Log in again; what you typed is kept.

### Change your password

1. Click **Settings** under **account** at the foot of the left column (not **admin** → **Settings**).
2. Open **Change password** and enter your **Current password** and a **New password (at least 12 characters)**.
3. Click **Change password**.

All your other sessions end, and your Telegram link is removed: connect Telegram again under Notifications.

### Reset someone's password (the Owner)

1. Open **People** (block **team**).
2. Click **reset password** next to the person. It is shown for local logins only, and not for yourself.
3. Enter a new password with 12 or more characters and click **Set**.

The person is logged out everywhere, and their Telegram link is removed.

There is no "forgot password" link. If the Owner is locked out, someone with access to the server runs `hyperhq admin password-set <username>`; see [ops/README.md](../ops/README.md#first-start).

---

## 3. Inbox

**Inbox** shows everything waiting for you, under **Waiting for you**. It refreshes every 10 seconds.

- **My tasks** lists open tasks assigned to you. Tasks still waiting for a release are not shown.
- Below come the cards and notices.

You see the items addressed to you, whatever department their task is in, and the shared items of your departments (those you are in or lead). Tick **All departments** to see every department's. Items without a task, and everything if you are in no department, always show.

Tasks handed to one of your departments and not yet given to anyone show as **Department inbox** cards under "needs you". Open the task and pick an assignee; see [Departments](#departments).

Who is notified about a shared item:

- **Approvals, plans and mail drafts**: the person who leads the task's department, and the person who created the task. If the department has no lead, or an agent leads it, the company admins are notified instead. If such a card is still open after 24 hours, the admins are notified as well.
- **Questions and agent changes**: all company admins and the person who created the task.
- **Everything else** (failed runs, budget, sync conflicts): all company admins.

If **Notices about sub-tasks** is set to the coordinating agent, two of them go there first; see [Notices about sub-tasks](#notices-about-sub-tasks).

Who may decide a card does not depend on this: anyone with write right on the task, and admins always.

### Cards you decide

| Card | What happened | What you do | Who may decide |
|---|---|---|---|
| **… wants to use …** (approval) | An agent wants to use a tool that needs a yes (see [Permission approvals](#permission-approvals)). The card shows the command, or the file and what would change; after a block by auto mode also **Blocked by auto mode: …**. The task is `blocked`, except while a `manual` run waits for the answer or an `auto` run goes on past a block. | Optionally enter a **Reason (optional)**. Click **Allow** or **Deny**. The waiting run goes on, or the agent is woken. What a yes covers: [Permission approvals](#permission-approvals). | Write right on the task's project. For a personal agent: its owner or an admin. |
| **… proposes a plan for …** | A manager agent proposes sub-tasks (see [Plan approval](#plan-approval)). The task is `blocked`. | Read the steps. Optionally enter a reason. Click **Approve** or **Reject**. On approval the sub-tasks are created and assigned. The agent is woken either way. | Write right on the task's project; owner or admin for a personal agent. |
| **Mail to …** | An agent wrote an e-mail draft. Agents can never send mail themselves. | Click **Send** or **Discard**. A failed send stays a draft and shows **Last attempt failed: …**. | Write right on the task's project; owner or admin for a personal agent. |
| **Gate …: …** | An agent asked an external approval gate for something risky (see [Approval gates](#approval-gates)). | Click **Approve** or **Deny** if the gate allows it here. Otherwise the card says **Decided at the gate itself.** | Company admins. |
| **… proposes a change to …** | An agent proposed a new `AGENT.md` for itself or one of its reports. | Click **Show AGENT.md** to read it. Click **Apply** (a new revision under your name) or **Reject**. | Company admins. |
| **… proposes a new agent …** | An agent proposed a new agent with its `AGENT.md`. | Click **Show AGENT.md** to read it. Click **Create** (the agent starts in the proposer's department) or **Reject**. | Company admins. |

Each card has **Task →** to open the task.

### Notices

Notices show a kind, a message, a count if it happened several times, **Open task →** and usually **Dismiss**.

| Notice | Meaning | What to do |
|---|---|---|
| **question** | An agent asked a question. Its task is `blocked`. | If the question has options, click one: each says what it leads to, and the agent's recommendation is highlighted. In the inbox you can undo the click for 6 seconds. The click posts **Answer: …** as your comment. Or open the task and answer with a comment in your own words. Your comment closes the question and wakes the agent. |
| **delivery review** | An agent wants to give a task to a person (see [Review before delivery](#review-before-delivery)). | Click **Let through** or **Reject**. Rejecting cancels the task. |
| **task assigned** | Someone gave you a task. | Open it. |
| **reminder** | A task of yours is due within a day, or due now. | Open it. |
| **review** | A task waits for your review: the review gate asks for it, or the agent ended two runs in a row without setting a status. | Set it to `done`, or back to `open` with a comment. |
| **roll up** | All sub-tasks of a task you created are finished, and its agent sums them up (only with [Notices about sub-tasks](#notices-about-sub-tasks) set to the coordinating agent). | Read it; the full report is in the task thread. |
| **run failing** | An agent's run failed several times in a row. Retries continue. | Look at the run protocol. Fix the cause or stop the work. |
| **run failed** | The runs failed as often as the agent's retry rule allows. The task is `blocked`. | Fix the cause, then set the task to `open` or comment to wake the agent. |
| **auth failure** | A stored credential was refused: runs use the next one and try the refused one again every 30 minutes, and the notice names both. With none left, or when the CLI's own login expired, the task is `blocked`. | If it stays refused, an admin replaces the credential (see [Claude access](#claude-access)); a blocked task is then reopened. |
| **credential exhausted** | A run found the credit of an API key used up. The notice says which credential runs use now, or that none is left and runs wait. | Add credit and click **Use again** under [Claude access](#claude-access) (or on the department's page), or add another credential. |
| **bypass refused** | An agent with `permission_mode: bypass` ran on a server or runner without a sandbox, so the run was in `auto`. | Turn the sandbox on, or change the agent's mode. |
| **connector missing** | A connector an agent should get is not available. | An admin fixes the connector or the agent. |
| **secret not granted** | A run started without a secret: the agent lists one that is not granted to it or does not exist, or it should get `GITHUB_TOKEN` and the merge-less twin is missing. The notice says which. | An admin sets or grants the secret (see [Secrets](#secrets)), or removes it from the agent. |
| **dependency cancelled** | A task this one waits for was cancelled. This task is `blocked`. | Remove the dependency or cancel this task. |
| **assignee without rights** | A person's rights changed and they can no longer work on this task. | Reassign the task. |
| **member left** | A member was removed. Their personal agents were paused. | Reassign their open tasks. |
| **budget warning…** / **budget exhausted…** | A budget reached 80 % or 100 % (see [Costs](#9-costs-and-budgets)). | Raise the budget or wait for next month. |
| **sync conflict** | A task or document changed in HyperHQ and in Nextcloud at the same time. | Compare; HyperHQ's version was kept. |

**Dismiss** closes a notice. You can dismiss your own notices. Shared notices need a company admin. Questions and delivery reviews cannot be dismissed: answer or decide them.

---

## 4. Board and tasks

### Board

**Board** shows tasks in columns: open, in progress, in review, blocked, done. Inside a column the most urgent tasks come first, then the newest.

- Pick a project in the list at the top, or **all projects**.
- The board shows the tasks of your departments. Tick **All departments** for the whole company.
- Tick **show cancelled** to add a cancelled column.
- Each card shows the assignee (`@agent` or a person), **awaiting approval** if held, due date, priority and labels.
- Change a task's status with the list on its card.

An admin can switch the board off for the company (see [Settings](#settings)). Then the **Board** link disappears.

### Create a task

Members and admins (or anyone with write right in the project).

1. On **Board**, click **New task**.
2. Fill in **Title** (required) and **Description**.
3. Pick an **Assignee**: **nobody yet**, an agent under **Agents**, or a person under **People**.
4. Optionally set **Due**, **Priority** (low, normal, high, urgent), **Project**, **Department**, **Goal** (active goals only) and **Labels** (comma separated).

Every task belongs to one department: its project's, otherwise yours (the first one you joined). If you pick another **Department** and no assignee, the task lands in that department's inbox, without a project of your own department.
5. Optionally pick **Files** to attach (see [Files on a task](#files-on-a-task)).
6. Click **Create**.

If you assign an agent, it starts at once, unless the task waits for dependencies. A person gets a **task assigned** notice. With files the agent starts once they are uploaded. If an upload fails, the task is created but the agent does not start: add the file on the task, then click **Start the agent** under **files**. If you close or reload the tab, that button is gone and nothing says the agent never started: comment to start it (a task in a department inbox needs an assignee instead).

Rules:

- A task has one assignee: an agent or a person.
- A person must be a member with write right in the task's project.
- Someone else's personal agent cannot be assigned. Only its owner or an admin can.

### Work on a task

Click a task title to open it. The page refreshes every 5 seconds.

| What | Where | Notes |
|---|---|---|
| Title and description | **Edit**, then **Save** | Only the fields you changed are saved. |
| Status | **Status** list | See [Task statuses](#task-statuses). |
| Assignee | **Assignee** list | Changing it stops the previous agent's running run and wakes the new agent. **nobody** clears it. |
| Priority | **Priority** list | |
| Due date | **Due** | Saved when you leave the field. Clear it to remove the date. People get a reminder a day before and at the due time. |
| Project, goal | **Project**, **Goal** lists | Moving a task to a project needs write right there too. |
| Labels | **add labels** / **edit labels**, then **Save** | Comma separated. |

Moving a task back to `open` wakes its agent. Setting it to `done` or `cancelled` stops its runs.

### Dependencies

A task can wait for other tasks. It starts when all of them are `done`.

1. On the task page, under **Waits for**, pick a task in **wait for another task…**.
2. Click **Add**.

Click **×** next to a dependency to remove it. Removing the last open dependency starts the task's agent. Cycles are refused.

If a dependency is cancelled, the waiting task becomes `blocked` and a **dependency cancelled** notice appears.

### Sub-tasks

Agents create sub-tasks (by delegation or an approved plan), and so can you. The task page shows **Part of** for the parent and **Sub-tasks** for the children. When all sub-tasks are `done` or `cancelled`, the parent's agent is woken (only if the parent has an agent as assignee).

Add one by hand (anyone with write right in the parent's project; the control is hidden otherwise and on finished tasks):

1. On the task page, under **Sub-tasks**, type a title into **add a sub-task…**.
2. Pick an assignee: **nobody**, an agent or a person.
3. Optionally open **waits for…** and select the open tasks it waits for (Ctrl/⌘-click for several).
4. Click **Add**.

The sub-task gets the parent's project and goal; a sub-task without a project stays in the parent's department. An assigned agent starts at once unless the sub-task waits for something; a person gets a **task assigned** notice.

### Hand a task over

A task changes its department only by handover (or when its whole project moves): you cannot put it into a project of another department. On the task page, pick another **department**. The task moves there, loses its assignee, loses its project unless that project belongs to the new department, and waits in the new department's inbox. The thread notes who handed it over. Finished tasks cannot be handed over.

Working together means sub-tasks: the task stays with its department, and an agent hands a sub-task to the other one (`create_subtask` or a plan step with `department`). When the sub-task is done, the parent's agent is woken as usual.

### Comments and @mentions

1. Write in the box at the bottom of **Thread**.
2. Click **Comment**.

What a comment does:

- It wakes the task's agent, unless that agent wrote it, or the comment @mentions only other agents and answers no question.
- It answers the agent's open questions on the task.
- `@name` wakes the named agent on this task. It can read the task and reply in the thread, but not change the task (on a `done` task it may take it over, see below); its reply, a comment or its final report, wakes the task's agent. Names are matched without regard to case. Mentions inside code blocks or `inline code` are ignored. Someone else's personal agent is not woken.

While the agent works on the task, the box says **goes to the running run of @agent**:

- **send** hands your comment to the running run, which reads it while it works. Once the agent has it, the comment shows **taken by the running run** and starts no new run. If the run ends before it took the comment, the agent gets it in its next run, as usual.
- **Interrupt** stops the running run and starts a new one with your comment. The task is not set to `blocked`, unlike **Stop**.
- A review run, a department lead's triage run and an @mentioned agent's answer-only run take no comments: your comment waits for the next run.

On a finished task:

- Your comment on a `done` task sets it to `open` and wakes its agent. It stays `done` if no agent is assigned, if the comment @mentions only other agents, or if it answers a reviewer's or department lead's question. Agents' comments wake nobody here.
- `@name` on a `done` task wakes that agent. It replies, or takes the task over: it becomes the assignee, the task is `open` again and a new run starts. The previous assignee is no longer assigned. With several agents named, the first to take over gets it.
- Comments on `cancelled` tasks wake nobody.

### Results and previews

Agents put files meant for people into the task's `results/` folder. They appear under **Results**.

- Click an image or text file name to preview it. Markdown is rendered.
- PDFs and other files open in a new tab.
- **Download** saves the file.

Task folders are removed 14 days after `done` or `cancelled` (instance setting). Results are copied to the project first and stay listed.

### Files on a task

People attach files (a PDF, a spreadsheet, a screenshot, a log) under **files** on the task, or in **New task**.

- Anyone with write right in the project can add and remove files. Everyone who sees the task can open them.
- Click an image or text file name to preview it; **Download** saves it; **Remove** deletes it for good.
- Every run of the task gets a copy and is told where it is. Agents cannot change the original. A file added while an agent works is seen from its next run on.
- Adding a file wakes nobody: comment to wake the agent.
- Limits: 16 MB per file, 32 MB and 50 files per task. A name that exists on the task (in any case) is refused: remove the old file first.
- Files are **never deleted automatically**, also not when the task folder is cleaned up. Remove what you no longer need.

### Documents on a task

- **Attach a document…**, pick one, **Attach**.
- **Detach** removes the link. The document stays.

### Runs and the run protocol

**Runs** lists every run of the task, newest first.

- Each run shows the agent, its state or outcome, why it started, and when.
- **Show protocol** shows what the agent did. A running run's protocol updates every second.
- Protocols are removed after 60 days (instance setting). Outcome, report and usage stay.

| Outcome | Meaning | What happens next |
|---|---|---|
| `success` | The run finished. Its report goes into the thread. | Nothing, if the agent set a status. If the task is still `in_progress`, it goes to `in_review` with a **review** notice (see below). |
| `waiting_human` | The agent asked a person, or needs a yes. | It is woken by the answer. |
| `stopped` | Someone stopped it. | Nothing. |
| `interrupted` | The worker restarted, or the remote host the run worked on stopped answering. | Queued again; does not count as a failure. A run waiting for a remote host shows "waiting for host …". |
| `rate_limited` | The credential the run used hit its rate limit. | Queued again at once on the next free credential, else after the reset (see [Claude access](#claude-access)). |
| `credit_exhausted` | The API key's credit is used up (`Credit balance is too low`). | Queued again at once on the next credential, with a **credential exhausted** notice. Does not count as a failure. |
| `auth_failure` | The credential was refused. | Queued again at once on the next free credential, with an **auth failure** notice. With none left: task `blocked`; when a retry of an already refused credential fails, queued for its next retry instead. |
| `error`, `crashed`, `timeout_silence`, `timeout_max_runtime` | The run failed. | Retried by the agent's retry rule. |

A task does not stay `in_progress` with nothing running. The briefing tells the agent to set `done` when it is finished. If its run succeeds and the task is still `in_progress`, the task goes to `in_review`, the thread gets a system note, and the person who created the task gets a **review** notice (without one, the notice is shared). This always goes to a person, whatever the review gate says. The task is left alone while another run is queued or running, or while it has unfinished sub-tasks.

### Stop a run

Click **Stop** next to a running run. You need write right on the task. A personal agent's run can only be stopped by its owner or an admin.

---

## 5. Agents

**Agents** shows the org chart: agents as a tree by `reports_to`. Badges show **paused** and **personal**.

Reading agents is open to everyone. Creating, changing and pausing them is for admins.

### Create an agent (admins)

1. On **Agents**, click **New agent**.
2. Edit the `AGENT.md` text.
3. Click **Create**.

### AGENT.md

An `AGENT.md` has YAML front matter between `---` lines, then the job description. The job description is added to Claude Code's default system prompt.

Full example:

```markdown
---
name: heimdall
description: Server operator for the homelab
model: claude-sonnet-5-5
effort: medium
title: Server Operator
role: worker
reports_to: sapi
connectors: [github]
skills: [deploy-guest]
secrets: [ssh-svc-ops, GITHUB_TOKEN]
permissions:
  may_push: true
  may_merge: false
  may_restart_servers: false
limits: { silence_timeout_min: 10, max_run_min: 60, chat_idle_min: 10 }
retry: { mode: backoff, notify_after: 3 }
ask_human: block
budget: { monthly_tokens: 20000000 }
session: fresh
---
You are Heimdall, the server operator. You keep the homelab's servers healthy.
Report what you changed and why.
```

| Field | Required | Values and default | What it does |
|---|---|---|---|
| `name` | yes | `a-z`, `0-9`, `-`, up to 64 characters, unique | The agent's handle for `@mentions`. |
| `model` | yes | A `claude` model id | The model of every run. |
| `description` | no | text | Shown in template lists. |
| `effort` | no | `low`, `medium`, `high`, `xhigh`, `max`. Default: `high` for managers and reviewers, else `medium` | The CLI's effort level. |
| `title` | no | text | Shown in the org chart. |
| `role` | no | `manager`, `reviewer`, `worker` | Sets the default effort. A `manager` must propose plans where plan approval is on. |
| `reports_to` | no | An agent or member name | Places the agent in the org chart. Loops are refused. |
| `connectors` | no | Names from the company's connectors | MCP servers the agent's runs get. |
| `skills` | no | Names from the company's skills | Skills each run gets a copy of. |
| `secrets` | no | Secret names | Secrets the agent expects. The list delivers nothing by itself: grants do (see [Secrets](#secrets)). |
| `hosts` | no | Remote host labels (`a-z`, `0-9`, `-`) | The agent works on these machines over SSH (e.g. `[xcode]` for a Mac). Its runs start only while a host with each label is reachable, not paused and has room; the run gets `ssh -F "$HYPERHQ_SSH_CONFIG" <label>`. Admins set hosts up under Admin → Remote hosts. |
| `permissions` | no | `may_*: true/false`, default all `false` | See [Rights](#rights-may_). |
| `limits.silence_timeout_min` | no | minutes, default `10`, `0` = off | A run with no output this long is stopped. |
| `limits.max_run_min` | no | minutes, default `60`, `0` = off | Longest run. |
| `limits.chat_idle_min` | no | minutes, default `10` (`0` means 10) | A live chat closes after this much quiet. |
| `retry` | no | `{ mode: backoff, notify_after: 3 }` (default) or `{ mode: fixed, attempts: N }` | What happens after a failed run, see below. |
| `ask_human` | no | `assume` (default) or `block` | `block`: a question ends the run, blocks the task and waits for a person. `assume`: the question is recorded as an assumption and the agent goes on, with its recommended option if it gave options. |
| `permission_mode` | no | `manual`, `auto` (default) or `bypass` | How much the agent does without a person, see [Permission approvals](#permission-approvals). On the agent's page: **Permission mode** under **allowed without asking**. |
| `budget.monthly_tokens` | no | number, at least 1 | The agent's monthly token budget. To stop an agent, pause it instead. |
| `session` | no | `resume` (default) or `fresh` | `resume` continues the agent's previous CLI session on this task: a follow-up run gets only the comments posted since its last run, not the whole briefing again. If resuming fails, or the AGENT.md changed since, the run starts fresh with the full briefing. `fresh` starts every run anew. A comment while the agent works on the task never starts a second run: it goes into the running run (see "Comments and @mentions"), or it waits, and all comments until the run ends go to one follow-up run. |
| `avatar` | no | 1 to 64 characters | Seed of the agent's pixel avatar; without it the name is the seed. **↻ reroll** on the agent's page sets a new one. |

Unknown fields are refused.

**Retry rules.** Failures are counted per agent and task, in a row.

- `backoff`: retries forever. The wait starts at 1 minute and doubles up to 1 hour. Every `notify_after` failures a **run failing** notice appears.
- `fixed`: retries after 1 minute, until `attempts` failures. Then the task is `blocked` and a **run failed** notice appears.

### Rights (`may_*`)

Without a right, the action is either refused outright or needs a person's approval in the inbox. Both only match how a command starts, so a script or another spelling gets around them (see [Known shortcuts](#known-shortcuts-in-the-code)). In `permission_mode: bypass` the refusals stay and the approvals are dropped: what "needs approval" below, and a force push with `may_push`, runs unasked. In `permission_mode: manual`, "Allowed" only means the right adds no rule: every command that is not read-only still needs a yes.

| Right | Without it | With it |
|---|---|---|
| `may_push` | `git push` is refused. | The agent may push. Force pushes still need approval. |
| `may_push_protected` | Force pushes need approval. | Force pushes are allowed (with `may_push`). |
| `may_merge` | `git merge` and `gh pr merge` are refused. An agent that lists `GITHUB_TOKEN` gets the merge-less token instead. | The agent may merge and gets the real `GITHUB_TOKEN`. |
| `may_delete_data` | `rm -r`, `rm -rf`, `rm -fr` need approval. | Allowed. |
| `may_restart_servers` | `systemctl restart`, `systemctl stop`, `reboot`, `shutdown` need approval. | Allowed. |
| `may_send_mail` | `sendmail`, `mail`, `mutt` need approval. | Allowed. The `send_mail` tool always makes a draft either way. |
| `may_edit_agents` | Agent changes become proposals for a person. | The agent may change itself and its direct reports, as long as the change gives nothing it lacks itself (a looser `permission_mode` counts). |

Anything else the CLI would ask about also becomes an approval card. How often it asks depends on the agent's [permission mode](#permission-approvals).

### Edit an agent (admins)

1. Click the agent's name.
2. Change the text under **AGENT.md**.
3. Click **Save as new revision**.

If someone saved a newer revision since you opened the page, the save fails. Reload and redo your change.

The header shows the model and effort. Under it:

- **Revisions** lists every saved version, newest first. **restore** saves an old version as a new revision. History is never rewritten.
- **Memory** lists the files the agent wrote to its memory (Claude Code's auto-memory, one folder per agent). Click a file to open it; edit it and click **Save**. Saving needs an admin.

### Pause an agent (admins)

Click **Pause** on the agent's page. A paused agent keeps its queue but starts no runs and takes no chats. Click **Resume** to continue.

### Skills (admins)

Skills are Claude Code skills kept in the company library. Agents use the ones listed under `skills:`.

1. On **Agents**, under **Skills**, click **New skill**, or click an existing skill's name.
2. Set the **Name** (`a-z`, `0-9`, `-`) and edit **SKILL.md**.
3. Click **Save**.

Extra files of a skill are kept and listed under **Also:**. They cannot be edited here. A file that starts with `#!` is made executable in each run, so a skill can call its scripts. To import existing skills, an admin runs `hyperhq admin skills-import` (see [ops/README.md](../ops/README.md#skills)).

### Templates and personal agents

Templates are `AGENT.md` files in git repositories, pinned to a commit. An admin adds the sources (see [Agent templates](#agent-templates)).

On **Agents**, **From a template** lists them.

- **Create** makes a company agent from a template (admins). You can type a different name first.
- **Create for me** makes a personal agent. It appears only for templates an admin approved for personal agents.

Personal agents have limits:

- The company must allow them (**People may create personal agents from approved templates**).
- Each person may have **Personal agents per person** of them (default 2).
- Their monthly budget is capped at **Monthly tokens per personal agent** (default 2,000,000).
- They sit outside the org chart and cannot be the company's reviewer.
- A template with `permission_mode: bypass` cannot create one.
- Only their owner or an admin can assign them tasks, @mention them, chat with them, stop their runs, or decide their approvals, plans and mails.
- Changing or pausing them needs an admin.
- When their owner leaves the company, they are paused.

---

## 6. Reviews and approvals

Four company settings decide who checks agents' work. Admins set them in **Admin** → **Settings**. Projects can override them (see [Projects](#projects)).

### Review before done (review gate)

Setting **Review before done**. When an agent sets a task to `done`, the task goes to `in_review` instead.

| Value | Who reviews |
|---|---|
| **no review** (default) | Nobody. `done` stays `done`. |
| **by a person** | The person who created the task gets a **review** notice. Without one, the notice is shared. |
| **by agent X** | Agent X is woken to review. It sets `done`, or comments and sets `open`, which sends the task back. |
| **by agent X, then a person** | Agent X reviews first. Its approval then goes to a person as above. |

A person reviews by setting the status to `done`, or to `open` with a comment. If the reviewer agent was removed or renamed, people review. A personal agent cannot be the reviewer.

The gate applies only when an agent sets `done`. A person's `done` is final.

### Review before delivery

Setting **Agents' tasks for people wait for the department lead's approval**. Default on.

When an agent creates a task for a person, the task is held. It shows **awaiting approval**.

- The person who leads the task's department decides. If nobody does, or an agent leads it, the company admins decide. After 24 hours the admins are notified in any case.
- On the task page or in the inbox, click **Let through** or **Reject**.
- Anyone with manage right in the project may also decide.
- Reassigning the task by hand also releases it.
- Rejecting cancels the task.

### Review after completion

Setting **The agent that asked for a task checks it when a person finishes it**. Default off.

When a person sets a task to `done` that an agent created, that agent is woken to check it. It may comment and set it back to `open`.

### Plan approval

Setting **Manager agents propose plans of sub-tasks for approval**. Default off (on until 0.7).

Agents with `role: manager` cannot create sub-tasks one by one. They propose all of them at once. The task becomes `blocked`, and a plan card appears in the inbox. Approve or reject it there.

The same goes for every agent, manager or not, that hands a sub-task to **another department**: with this setting on, it must be a plan step, so a person sees it before another department's time is spent.

### Notices about sub-tasks

Setting **Notices about sub-tasks**. Default **to people**. A project can set its own (`all` is to people, `lead` is to the coordinating agent).

With **to the coordinating agent**, the agent assigned to the parent task looks into a sub-task whose runs keep failing while retries go on, or whose run ended without setting a status. It is woken by a comment on the parent task, which costs extra runs. You are not sent these notices, but they stay in the inbox. When all sub-tasks are finished, the person who created the parent task gets one summary (**roll up**). If the agent sets no status, the summary comes with the **review** notice instead. Nobody gets one if an agent or a routine created the parent task.

Still sent at once: questions, approvals, plans, mails, gate and sudo requests, agent changes, delivery reviews, reviews the review gate asks for, tasks and reminders for you, and anything that blocks a task (for example **run failed**). If no agent can look into it (none is assigned or it is paused, it also does the sub-task, or the parent task is finished, blocked or waiting for another task), people get the notice as usual.

### Permission approvals

Each agent has a `permission_mode`. Its [rights](#rights-may_) apply on top. An agent without the field is `auto`.

**After the upgrade** every existing agent is `auto`.

| Mode | What runs without a person | When a card appears |
|---|---|---|
| `manual` | Reading files, read-only commands such as `ls` or `cat` (the CLI's own list), and HyperHQ's tools. | Everything else the CLI asks about: file edits, other commands, web fetches, connector tools. |
| `auto` (default) | Whatever Claude's auto mode lets through. | An action the rights mark "needs approval", and a block by auto mode's classifier. |
| `bypass` | Everything, without questions or classifier. A command that starts with `git push` (without `may_push`), `git merge` or `gh pr merge` (without `may_merge`) is still refused; a script or another spelling of it runs unasked. | Normally none. Plans, mail drafts, gate requests, `request_sudo` and agent questions work as before. |

**A block files a card; the run goes on (`auto`).** The agent gets the classifier's reason and is told not to reach the same thing another way, but to go on with the rest of the task. When its run ends, an undecided card decides what happens: if the agent left the task open, the task is `blocked` until you decide, and the decision wakes the agent. If it set a status itself (for example `in_review`), the card stays. If it finished the task (`done` or `cancelled`), it managed without, and the card is withdrawn. A yes given while the run still goes wakes the agent after it. After several blocks the CLI may ask instead; that ends the run with a card, like a rule that needs approval. A task that is already `done` or `cancelled` stays so (also for a `manual` agent or a rule that needs approval): its card is for your information, and a decision wakes nobody. (Until 0.7 the first block ended the run.) If the classifier gave no verdict (it was unavailable), there is no card. If HyperHQ cannot read the blocked call, the card shows the raw data and a yes on it lets nothing run.

**`manual` waits.** The run waits 4 minutes for your decision. In time, the same run goes on. After that the task is `blocked`, the run ends and a later decision wakes the agent. While it waits, the run's other HyperHQ tool calls wait too.

**What a yes covers.** One agent on one task:

- A command: the same command with the same `run_in_background` and `timeout`, once, within 24 hours. Its description may differ. Running it again asks again.
- A file edit (`Edit`, `Write`, `NotebookEdit`): the same file, once, within 24 hours. A newer request for the same file replaces an undecided card. If the woken run ends without using the yes, it is gone (a run that failed and is retried keeps it).
- Any other tool: exactly the same input, for 24 hours.

What runs is the input shown on the card, even if the agent wrote something else the second time. A **Deny** of a command or another tool holds for 24 hours for that agent and task; a denied file edit is refused once. If HyperHQ cannot check a call against your decisions, the call is refused.

**`bypass` needs a sandbox** (bubblewrap on the server, or the runner's own). On a server or runner without it the run is in `auto`, with a **bypass refused** notice. Remote hosts reached over SSH are never sandboxed. Chats, runs where the agent was only @mentioned, review runs and a lead's triage runs are in `auto`.

**Chats, mention runs, review runs and a lead's triage runs** file no approval cards, in any mode: what would need a yes is refused, and the agent is told to ask in a comment. These agents are not the task's assignee, so a decision could not wake them.

**Who may loosen a mode** (`manual` < `auto` < `bypass`): admins. An agent cannot do it on its own: a looser mode in its `propose_agent_change` becomes a proposal that a person decides, and a new agent looser than its proposer is refused.

---

## 7. Chats

A chat is a live conversation with one agent.

### Start a chat

Members and admins.

1. Open the agent on **Agents**.
2. Click **Chat**.
3. Type a message and click **Send**.

**The agent is answering…** shows while you wait. **live** shows while the agent's process is running.

While the agent works, its steps appear between your message and its answer: the text it writes between tool calls and each tool call (for example `▸ Bash(cargo test)`, or `▸ hyperhq · get_task(…)` for a HyperHQ tool). The line reads **@agent is working · 3 steps**. Once the answer is there the steps fold into that line; click it to open them again. Text that the answer repeats is not shown twice. The answer itself still comes whole, not word by word. Steps are kept as long as run protocols (`protocol_keep_days`, 60 days); the messages stay.

Messages, comments and the agent's steps are shown as Markdown: **bold**, `code`, lists, tables, code blocks and links. A single line break stays a line break.

What to know:

- A chat ends after the agent's `chat_idle_min` of quiet (default 10 minutes), or when you click **End chat**. Your next message starts a new process that gets the chat history.
- In a chat the agent can only read: tasks, comments and documents. It cannot change anything or ask for approvals. A `bypass` agent chats in `auto`.
- Two chats run at a time per company by default. If all are busy, try again shortly.
- A paused agent or a used-up budget refuses chats.
- Only you and company admins see your chat.
- **Chat** always starts a new chat. There is no list of past chats in the UI.

### Turn a chat into a task

Click **Turn into task**. HyperHQ creates a task for the chat's agent. The title is your first message; the description is the transcript. The page opens the task. Afterwards the chat shows **Task →**.

---

## 8. Documents

**Docs** is the company wiki. An admin can switch documents off for the company or a project.

### Find and create pages

- Type in **Search titles and text** to search.
- Each page shows its project (or **company**), revision and last change.
- To create a page: under **New page**, enter a **Title**, pick **Belongs to** (**the company** or a project), click **Create**.

Members can create and edit pages.

### Edit a page

1. Open the page and click **Edit**.
2. Change **Title** and **Text (Markdown)**.
3. Click **Save**.

The page is shown as plain text, not rendered Markdown.

**Conflicts.** If someone saved the page while you edited it, your save fails. The version saved meanwhile appears under **Saved meanwhile (rev N)**. Merge what you need into your text, then click **Save merged text**. That replaces the other version, so merge first.

### Passage comments

1. Select a passage in the page text.
2. Write **Your comment on this passage**.
3. Click **Comment**.

Comments list the quoted passage, author, time and revision. **passage changed** means the quoted text is no longer in the page. Click **Resolve** when done.

### Revisions

Click **Show revisions**, then **rev N** to read an old version. **Close** hides it. Old revisions cannot be restored from the UI; copy the text into a new edit instead.

**Attached to** lists the tasks the page is attached to.

### Notes

**Notes** is for an idea that is not a task yet. A note is plain Markdown, without a due date or checkboxes; the list shows its first line.

- **Private.** Only you see your note. Admins and the Owner do not see it in the UI or the API, and it is not in the audit log (the log only records that a note was created, changed or deleted). Whoever runs the server can still read the database.
- **Agents never see notes**, shared or not: no agent tool reads them. A note reaches an agent only as a task.
- **New note** (`n`): write the text, click **Save**. On the note's page, **Edit** (`e`) changes it and **Delete** removes it for good.
- **Share with…**: pick a department, a project or a person. A department means its members and its lead; a project means the people of its department and everyone with a right on the project. They find the note in their **Notes** list as **shared by** you and can read it. Only you edit, share, delete or turn it into a task, and only you see with whom it is shared. **×** next to a name stops sharing.
- **Turn into a task**: pick a department or project (or leave **in your department**) and click the button. The task gets the note's first line as its title and the whole text as its description, so from then on everyone who sees the task reads that text. The note stays and shows **Turned into a task →**; it becomes a task only once.

---

## 9. Costs and budgets

**Costs** shows usage for one month. Everyone in the company can see it.

- Pick a **Month**.
- The top line shows tokens, cost and runs.
- Tables show usage **By agent**, **By project**, **By department** and **By model**. A run counts for the department of its task, also when an agent of another department did the work; a chat counts for the agent's department.

Tokens count input, output and cache writes of every model, sub-agents included. Cost is the CLI's API-equivalent estimate, not a bill.

### Budgets

Budgets are monthly token limits.

| Budget | Set where | Who |
|---|---|---|
| Agent | `budget.monthly_tokens` in its `AGENT.md` | Admins |
| Project | **Costs** → **Set a budget** | Admins |
| Department | **Costs** → **Set a budget** | Admins |
| Company | **Costs** → **Set a budget** | Admins |

To set a project, department or company budget:

1. Click **Set a budget**.
2. Pick **the company**, a department or a project.
3. Enter **tokens a month**.
4. Click **Save**.

**remove** deletes a project, department or company budget.

What budgets do:

- Each budget shows a bar of used / limit.
- At 80 % a **budget warning** notice appears, once per month.
- At 100 % runs stay queued, and chats are refused, until next month or a higher budget. A **budget exhausted** notice appears. Nothing fails.
- A run counts against its agent's, its project's, its department's and the company's budget. Each one stops runs on its own.
- Department budgets are independent of the company budget; they need not add up to it.
- Work for another department counts against the department the **task** belongs to, because that department asked for it.

---

## 10. Company settings

Everyone sees **Projects**, **People** and **Mission & goals**; the rest sits in the **admin** block. Pages you may not use show "not allowed".

### Mission

Edit the text under **Mission** (page **Mission & goals**) and click **Save mission**. Admins only.

### Goals

Below the mission on the same page.

- Type a title and click **New goal**.
- Change a goal's status: active, achieved, dropped. Only active goals can be picked for new tasks.
- **part of** places a goal under another goal.

Admins only.

### Projects

Type a name and click **New project**. Admins only.

Click **edit** next to a project:

| Field | Meaning | Who |
|---|---|---|
| **Name**, **Description** | | Admins, project managers |
| **Repository (git URL; a worktree per task)** | `https://`, `ssh://` or `user@host:path`. Each task gets its own clone on a branch `task/<task id>`. Agents push their branch; they must never push the default branch. | Admins |
| **Repository token** | Only for `https://github.com/` repositories: the secret whose token HyperHQ uses to clone and fetch a private repository. **company GitHub token** takes `GITHUB_TOKEN_NO_MERGE`, else `GITHUB_TOKEN`. See [Private GitHub repositories](#private-github-repositories). | Admins |
| **Folder on the server (linked into each task)** | An absolute path to an existing directory outside HyperHQ's data. Runs can write in it. | Admins |
| Connectors | Connectors every run in this project gets, besides the agent's own. | Admins |

Click **Save**.

#### Private GitHub repositories

HyperHQ clones a project's repository once on the server, before the first run, and fetches it before every new task. For a private repository on `https://github.com/` it needs a token that can read it:

1. On GitHub: Settings → Developer settings → Fine-grained tokens → new token, repository access only the project's repository, permission **Contents: Read-only**.
2. In HyperHQ, under [Secrets](#secrets), add the token under a name of your choice (for example `REPO_READ_WORKBENCH`).
3. Edit the project, enter the `https://github.com/…` URL as **Repository**, pick the secret as **Repository token**, click **Save**.

Without a chosen secret HyperHQ uses the company's GitHub connector token: `GITHUB_TOKEN_NO_MERGE`, else `GITHUB_TOKEN`. A token of its own per project has the fewest rights. The token goes to git through its environment and only to `https://github.com/`: it is not written into the repository's config, the remote URL or an error message, and a public repository is fetched as before. `ssh://` and `user@host:path` URLs use the server's SSH setup instead.

The token is only for HyperHQ's clone. Agents push and open pull requests with their own GitHub connector.

Template sources on `https://github.com/` are fetched with the company's GitHub connector token in the same way.

Under **Rights in this project**, pick a right per member, or **company role** to remove the override.

Under **Remove project** at the bottom of the edit popup, company admins have three choices:

| Choice | What happens |
|---|---|
| **Archive** | The project is hidden from lists and pickers and takes no new tasks or routines; its routines are paused. Tasks already in it carry on and may still get sub-tasks. **Show archived** lists it again; **Unarchive** brings it back (routines stay paused). Its name stays taken. |
| **Delete, keep contents** | The project, its rights, settings, grants, budget and mirror links go. Tasks, documents and routines stay without a project, so more people may see them; routines are paused. A document whose title already exists company-wide gets the project name appended. For a repository project, old working copies of kept tasks lose git. |
| **Delete everything** | Also removes its tasks, comments, documents, routines, run protocols, inbox entries, task files and attachments. Token and cost figures stay. A task elsewhere that depended on an unfinished one is blocked and shows up in the inbox; a parent task elsewhere that has no open sub-task left is woken. A task moved out of the project earlier keeps its result files on the server, and the server's copy of the repository stays while such a task's working copy borrows from it, so nothing in that copy is lost. |

Both deletes ask you to type the project name. They are refused while a run of the project is running. A queued run that has not started (for example of a paused agent or under a used-up budget) waits on with its task when you keep the contents, and is dropped when you delete everything. Delete everything is also refused while one of the tasks waits for an approval gate, still holds its credential, or has a mail being sent; keep contents leaves these with their tasks. The git repository, the server folder, whatever is already in Nextcloud and the audit log are never touched.

Click **settings** next to a project to override company settings for it. Pick **company (…)** to follow the company again. A project can override: review before delivery, review after completion, plan approval, review gate (**none** or **human**), documents, and the git author (**name** and **e-mail**; they save when you leave the field, and an empty field follows the company). Switching the board off is a company setting only.

### Members

Admins see all members with:

- A **Role** list: member, admin.
- **reports to**: another member, for the org chart only. Who approves what follows the [department lead](#departments).
- **remove**: ends the membership. Their personal agents are paused, their notices are closed, and admins get a notice about their open tasks.

The Owner also sees:

- **missing from the directory** next to a directory person whose LDAP entry is gone. They cannot sign in until the entry is back.
- **add a person…** and **Add as member**: add an existing login to this company as a member.
- **Create a login for someone new**: enter **Username**, **E-mail**, **Name** and a **First password (at least 12 characters)**, then click **Create login**. Then add the person as a member. Tell them to change their password.
- **reset password**: see [Signing in](#reset-someones-password-the-owner).

With LDAP, the directory decides membership in the company only when `[[ldap.groups]]` are configured. Without any, LDAP decides only login and Owner (`admin_group`); add people to the company by hand.

### Settings

| Setting (UI label) | Default | Meaning |
|---|---|---|
| **Agents' tasks for people wait for the team lead's approval** | on | [Review before delivery](#review-before-delivery). |
| **The agent that asked for a task checks it when a person finishes it** | off | [Review after completion](#review-after-completion). |
| **Manager agents propose plans of sub-tasks for approval** | off | [Plan approval](#plan-approval). |
| **Notices about sub-tasks** | to people | [Notices about sub-tasks](#notices-about-sub-tasks). |
| **Documents** | on | Off hides **Docs** and refuses document work. |
| **Board** | on | Off hides the **Board** link. |
| **People may create personal agents from approved templates** | off | [Personal agents](#templates-and-personal-agents). |
| **Review before done** | no review | [Review gate](#review-before-done-review-gate). |
| **Personal agents per person** | 2 | Click **Save** after changing. |
| **Monthly tokens per personal agent** | 2000000 | Click **Save** after changing. |
| **Language of agents' texts for people** | `en` | A language code like `de`. Agents then write comments, reports and documents for people in that language. Code and commits stay English. |
| **Commit author name**, **Commit author e-mail** | `{agent}`, `{agent}@hyperhq.invalid` | Who agents' git commits are by (author and committer). `{agent}` becomes the agent's name, so `{agent}@example.org` gives each agent its own address. Projects can set their own (see [Projects](#projects)); a chat follows the company. A GitHub noreply address (`<id>+<login>@users.noreply.github.com`) links the commits to that account. |

### Departments

**Departments** (`5`) lists the company's departments, each with its lead, its people and its agents in reporting order. Everyone sees all of them. A new company has one department, **General**, led by the Owner.

Every agent, project, routine and task belongs to exactly one department. A person can be in several; a new member starts in the oldest department.

A department's page has:

- **lead**: one person or one agent (an agent leads at most one department). The lead triages the inbox, has manage right on the department's projects, and edits its routines and people. A person who leads is also asked first about the department's approvals. An agent lead is woken for each new inbox card and assigns it with its `triage` tool; it never decides approvals.
- **inbox**: tasks handed to the department that nobody has been given yet. Pick a project and **give to…** an agent or person of the department. Anyone with write right can do this, not only the lead.
- **budget this month** and **runs at once**: the department's token budget (see [Costs](#9-costs-and-budgets)) and how many of its tasks agents may work on at the same time. Without a limit of its own only the company's limit applies. A run over the limit waits; other departments' runs still start.
- **people**, **agents**, **projects**: who and what belongs to it.
- **secrets and connectors**: what the department was granted (see [Secrets](#secrets) and [Grants](#grants)).
- **routines**: see below.

What admins do:

- **New department**, **Edit** (name, description, lead, runs at once), add and remove people.
- Move an agent: pick the department on the agent's page. Its `reports_to` must name someone in the new department or that department's lead; a department's lead agent may report to anyone, which links the departments in the org chart. The owner of a personal agent can move it between their own departments.
- Move a project: **edit** it on **Projects** and pick the department. Its open tasks move along; finished tasks keep their department.
- **Merge into…**: agents, projects, routines, tasks, people and grants move to the other department, then this one is deleted, with its budget and its Claude credentials.
- **Delete**: only for an empty department, and never the last one.

### Grants

Secrets and connectors reach a run only if an admin **granted** them, in two different ways.

**Secrets**: the grant alone delivers. An admin picks who gets the secret:

| Recipient | Who gets it | When |
|---|---|---|
| everyone | every company agent | tasks and chats |
| a department | the agents of that department | tasks of that department only, not chats |
| an agent | that agent | tasks and chats |

- Recipients add up. Pick them on the secret under **Secrets**; a department can also be granted on its page, an agent on the agent's page. Projects take no secrets.
- Personal agents get only secrets granted to them directly.
- An agent working on another department's task gets neither its own department's secrets nor that department's.
- An agent's `secrets:` list delivers nothing by itself. When an admin saves an agent (form, `AGENT.md`, restoring a revision, applying an agent's proposal), names added to the list are granted to that agent and removed names lose that grant. Names that cannot be granted are skipped. Lists written by agents or taken from templates grant nothing.
- The Inbox names the secrets an agent's proposal would grant before you apply it. A proposal whose agent changed after it was filed can only be rejected; this includes agent proposals still open from before this update.
- Removing an agent's direct grant also removes the name from its list.

**Connectors**: an agent's `connectors:` list says what the agent wants; the grants say what a department or project may use. A run gets what is in both.

1. Open the department's page, or **edit** the project on **Projects**.
2. Under **secrets and connectors** (on a project: connectors only), pick from **grant a connector…**. It saves at once. **Remove** takes a grant back.

- A connector brings the secrets it refers to (`secret:NAME`); the list names them. They need no grant of their own, but an agent gets them as secret files only with a secret grant.
- A connector listed on a project for every run counts as granted to that project.
- A chat has no task: for connectors, the grants of the agent's department apply.
- Something an agent lists without a grant is skipped. A **connector missing** or **secret not granted** notice appears in the inbox.
- Claude credentials are not granted: the worker picks one per run (see [Claude access](#claude-access)). An agent that lists one under `secrets:` does not get it.
- Deleting a secret or connector removes its grants.
- Grants decide what a run receives, not where a run may send it.

### Routines

A routine creates a task on a schedule, by hand, or by webhook. Routines live on their department's page; its lead and the admins create and change them. Whoever sets a routine's project or agent needs the right to create that task themselves (write right in the project; a personal agent only by its owner or an admin). The task belongs to the routine's department, or to its project's if it has one.

1. On the department's page, click **New routine**.
2. Fill in **Name**, **Cron**, **Task title**, **Task description**, **Agent** and **Project**.
3. Pick what happens **While the last task is open**:
   - **skip**: no new task.
   - **queue one more**: the new task waits for the open one.
   - **start another**: a new task right away.
4. Click **Create (disabled until you enable it)**.
5. Tick **enabled**.

**Cron** has five fields (minute hour day month weekday) in the server's time, e.g. `0 7 * * 1-5`. Aliases like `@daily` work. Leave it empty for by hand or webhook only.

Other actions:

- **run now** fires the routine at once, also while it is disabled (to try it before switching it on). Any member with write right in its project may do it.
- **edit**, **delete**.
- **add webhook** shows a URL and a token, once. Send `POST` to the URL with the header `X-HyperHQ-Token: <token>`. The webhook fires at most once a minute and answers 401 while the routine is disabled. **remove webhook** turns it off. Adding it again makes a new token.

By default the request body is ignored. Tick **Pass the webhook body to the task** to hand it on, e.g. the text of an alert:

```bash
curl -X POST -H "X-HyperHQ-Token: $TOKEN" --data-binary @alert.json https://hyperhq.example.org/hooks/<routine id>
```

- The body is added below the task description, marked as data from an outside system. If the firing is skipped, it goes into the comment on the open task.
- It must be text (UTF-8) of at most 16 KB: larger answers 413, anything else 400, and nothing fires.
- Whoever has the token then writes text the agent reads. The mark lowers the risk of prompt injection (smuggled-in instructions), it does not remove it: give such a routine to an agent with few rights.

### Agent templates

Admins add git repositories that hold `AGENT.md` files, in the **template sources** pane on the **Agents** page. Every `AGENT.md` at any depth is a template.

1. Click **Add source** (`S`), enter **Name**, **Git URL** and **Commit** (the full 40-character hash).
2. Click **Add**.

To move a source to a new commit:

1. Click **Update…**.
2. Enter the **New commit**.
3. Click **Show diff** and read the changes.
4. Click **Pin this commit**.

Tick **people may use it for personal agents** on a template to approve it for personal agents.

### Connectors

Connectors are MCP servers agents may use. Admins manage them under **Integrations → Connectors**.

1. Click **New connector**.
2. Pick a kind: **GitHub** (GitHub's hosted server, without `delete_repository`; enter a token without merge rights and one that may merge), **Nextcloud** (`nextcloud-mcp-server` through `uvx`; enter URL, user and an app password), **Other server (URL)** (an optional token is sent as `Authorization: Bearer`), **Program on the server**, or **JSON**.
3. Fill in the fields. Click **Add connector**.

Tokens and passwords become company secrets named `<connector>:token` or `<connector>:password`; the connector refers to them. **GitHub** saves its two tokens as `GITHUB_TOKEN_NO_MERGE` and `GITHUB_TOKEN` instead, so the `may_merge` lock applies; an empty field keeps the saved token. **Edit** shows a connector as JSON, for example:

```json
{
  "name": "github",
  "kind": "stdio",
  "command": "/usr/local/bin/github-mcp-server",
  "args": ["stdio", "--toolsets=default,actions", "--exclude-tools=delete_repository"],
  "env": { "GITHUB_PERSONAL_ACCESS_TOKEN": "secret:GITHUB_TOKEN" }
}
```

The **GitHub** kind turns on GitHub's default toolsets (code, issues, pull requests, the user) plus Actions, and leaves out `delete_repository`: it sends the headers `X-MCP-Toolsets: default,actions` and `X-MCP-Exclude-Tools: delete_repository`. A program on the server takes the same as `--toolsets=…` and `--exclude-tools=…`, as above. To change the set, edit the connector's JSON; GitHub's [server configuration guide](https://github.com/github/github-mcp-server/blob/main/docs/server-configuration.md) lists the toolsets and tools.

- `kind` is `stdio` (a program on the server, absolute path) or `http` (a `url`, optional `headers`).
- A value `secret:NAME` is replaced by the company secret `NAME` for each run; `Bearer secret:NAME` puts `Bearer ` before it (for an `Authorization` header). The `may_merge` lock applies here too.
- Names use `a-z`, `0-9`, `-`. `hyperhq` is reserved.

Agents get the connectors listed under `connectors:` that the task's department or project was granted (see [Grants](#grants)), plus their project's. **Edit** and **Remove** change or delete one.

### Approval gates

An approval gate is an external service that decides risky requests and may hand out a short-lived credential. The protocol is in [docs/approval-gate-interface.md](approval-gate-interface.md). Admins manage gates.

1. Store the gate's bearer token as a company secret.
2. Under **Approval gates**, enter a name, the gate URL and the name of that secret.
3. Click **Add gate**.

**Remove** deletes a gate. Runs never receive a secret used as a gate token.

### Nextcloud Deck mirror

The mirror shows a project's tasks as cards on a Nextcloud Deck board, and documents as files in a Nextcloud folder, in both directions. HyperHQ stays the source of truth. Admins set it up.

1. Store a Nextcloud app password as the secret `NEXTCLOUD_MIRROR_PASSWORD`.
2. Enter the Nextcloud URL and user, click **Save**.
3. To link a board: pick a project, enter the board id and the map from task status to Deck stack id, e.g. `{"open": 1, "in_progress": 2, "done": 3}`. `open` is required; statuses without a stack use the `open` stack. Click **Link board**.
4. To link documents: pick **company-wide documents** or a project, enter a folder like `HyperHQ/Docs`, click **Link folder**.

The mirror runs every minute. **Sync now** runs it at once and shows how many changes it made. **Unlink** removes a board or folder link.

Conflicts never lose an edit:

- A task and its card both changed: HyperHQ's version wins. Deck's version goes into the task thread, with a **sync conflict** notice.
- A document changed on both sides: Nextcloud's text is saved as a separate page, with a **sync conflict** notice.

### Secrets

Values go in and never come out. Admins manage them.

1. Under **Secrets**, enter a name (letters, digits and `_ - . :`) and a value.
2. Click **Set secret**. The same name replaces the value.

**delete** removes a secret.

Agents get the secrets granted to them, to their department or to everyone (see [Grants](#grants)). Each run gets them as files in a private folder that only this run can read; the agent is told where.

These names have a fixed meaning:

| Name | Use |
|---|---|
| `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY`, `ANTHROPIC_API_KEY_FALLBACK` | Not secrets any more: Claude credentials live under [Claude access](#claude-access). Older installs' values move there when the worker starts. |
| `GITHUB_TOKEN` | A token that may merge. Only agents with `may_merge` get it. |
| `GITHUB_TOKEN_NO_MERGE` | The merge-less twin. Agents without `may_merge` that are granted `GITHUB_TOKEN` get this one under the name `GITHUB_TOKEN`; it needs no grant of its own for that. If it is missing, they get none. |
| `MAIL_SMTP_URL`, `MAIL_FROM` | Used to send mail drafts people approved, e.g. `smtps://user:password@mail.example.org:465`. Runs never get them. |
| `NEXTCLOUD_MIRROR_PASSWORD` | The Nextcloud mirror's app password. Runs never get it. |

How to get a subscription token is in [ops/README.md](../ops/README.md#subscription-login-for-agent-runs).

### Claude access

Agents run the `claude` CLI with exactly one Claude credential per run. Admins keep them as an ordered list under **Admin → Claude access**; values go in and never come out.

| Kind | What it is |
|---|---|
| **API key** | An Anthropic API key, billed per use. Add as many as you like. |
| **Subscription token** | A token from `claude setup-token` (see [ops/README.md](../ops/README.md#subscription-login-for-agent-runs)). Anthropic's terms expect a subscription to be used by one person as usual, and products that run agents to use API keys (https://code.claude.com/docs/en/legal-and-compliance). |

1. **Add credential** (`a`): pick the kind, optionally a label (default "API key 2", "Subscription"), paste the value. It goes to the end of the list.
2. Set the order: drag a row by its handle ⠿ (mouse or finger), or select it with `j`/`k` and move it with `J`/`K` (the toast offers **Undo**), or use the ↑ ↓ buttons.
3. **Replace** puts in a new value, **Rename** changes the label, **Remove** deletes it.

A department's page has the same list under **claude access**. Its runs try the department's list first, then the company's.

A run takes the first credential from the top that is not

- **used up**: a run got `Credit balance is too low`. It stays skipped until you add credit and click **Use again**, or replace the value. A **credential exhausted** notice says which one runs use now.
- **refused**: a run failed to log in with it (a broken or revoked value, or an error that passes). It is skipped for 30 minutes, then tried again; a retry that is refused again waits another 30 minutes, without a new notice. Replace the value or click **Use again** to end the wait at once. An **auth failure** notice says which one runs use now; once a run gets through with it, a later refusal files a new one.
- **rate-limited**: until its reset, or until you click **Use again**. Each credential has its own limit: a rate-limited subscription token does not hold back another one.

The page says which one runs use now and why, e.g. "Runs use API key 2 since 14:02: API key 1: credit used up since 14:02." When none is free, runs and new chats wait. With no credential at all, runs use the CLI's own login.

`hyperhq setup` asks for one credential (subscription token or API key) and stores it as the first in the company's list. Older installs: the secrets `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY_FALLBACK` and `ANTHROPIC_API_KEY:<department id>` move into the lists the same way (with the fallback key, the subscription stays first).

### Service keys

Service keys let other programs use the company API. Admins manage them.

1. Enter a key name.
2. Tick the **Scopes** it needs.
3. Click **Create key**. Copy the key now; it is shown once.

**revoke** ends a key.

A program sends `Authorization: Bearer <key>` to `/api/company/…`. A key reaches only these routes:

| Scope | Routes |
|---|---|
| `tasks:read` | `GET /tasks`, `GET /tasks/{id}`, `GET /projects` |
| `tasks:write` | `POST /tasks`, `PATCH /tasks/{id}` |
| `comments:write` | `POST /tasks/{id}/comments` |
| `agents:read` | `GET /agents` |
| `runs:read` | `GET /tasks/{id}/runs`, `GET /runs/{id}`, `GET /runs/{id}/events` |

### Audit log

Click **Show the audit log**. It lists every change, newest first, 200 at a time. **older entries** loads more. Admins only. The log cannot be edited.

### CLI version

The `claude` CLI version is pinned for the instance and can be pinned per company. A new version is only used after a test run passes. The owner does this with `hyperhq admin cli-install`, `cli-pin` and `cli-rollback`; see [ops/README.md](../ops/README.md#install). There is no UI for it.

---

## 11. Notifications

HyperHQ tells you when something waits for you. Set it up on your profile: click your name at the top right.

Which channels you see depends on the instance:

| Channel | Setup | Always available |
|---|---|---|
| **Push to browsers and phones** | Click **Enable on this device** and allow notifications. Repeat on each device. | yes |
| **Webhook** | Enter an https **URL** with a public host name and a **Signing secret (at least 16 characters)**. Click **Save**. | yes |
| **Telegram** | Click **Connect Telegram**, then **Start** in the chat that opens. No chat id needed. | Only if the Owner set up a bot |
| **E-mail** | Enter your **Address**. Click **Save**. | Only if the Owner set up SMTP |

- **Send a test** sends a test message.
- **Remove** deletes a channel or a push device.
- The **on** box switches Telegram or e-mail off and on. A webhook is removed instead.
- A Telegram chat belongs to one person: connecting it again from another account moves it. If you see **Open Telegram**, the browser blocked the new tab; click it.
- A chat id typed in an older version keeps receiving notifications. Click **Connect again** to be able to reply.

Replying in Telegram:

- Reply (Telegram's reply function) to a notification about a task. Your text becomes a comment on that task, written as you, with your rights. If the agent has an open question on the task, the comment answers it, and the bot says so.
- You can also answer without replying, unless a chat with an agent is open (see below). If one question sent to this chat is open, your next message answers it, and the bot says which question it was. If several are open (or the question is newer than your message or was asked again in other words), the bot lists up to eight with a numbered button each: press the number your message answers. For an older question, reply to its notification. Nothing is posted before you press, or when no question is open. Commands such as `/help` are never posted; a path such as `/dev/sda1` is a normal answer.
- Approvals, plans, mail drafts, gate requests, agent changes and delivery reviews come with two buttons (**Allow**/**Deny**, **Approve**/**Reject**, **Send**/**Discard**, **Approve**/**Deny**, **Apply**/**Reject**, **Let through**/**Reject**). A press decides as you, with your rights, exactly like the inbox; the bot answers and removes the buttons once it is decided. A reason cannot be given from Telegram. The buttons need a connected (not typed-in) chat. The message shows a plan's summary but not its steps, a mail's recipients and subject but not its text, a gate request's action but not its detail, and a delivery review's task title: open the link to read them first. A request too long for the message comes without buttons, and so do an agent change that gives the agent anything new (a right, secret, host, connector, skill, more budget or limits, another model, role or manager, a looser permission mode), or one that rewrites an agent running in a looser mode than its proposer, and a proposed new agent: decide those in HyperHQ, where you see the AGENT.md. A gate that decides for itself answers a press with "decided at the gate itself".
- A question with options has one button per option; ★ marks the agent's recommendation. A press posts **Answer: …** as your comment, and the buttons go. If the question was answered or asked again in the meantime, nothing is posted. You can still answer in your own words. A question too long for the message comes without buttons.
- A reply decides nothing: use the buttons, or decide in HyperHQ. The bot says so and links to it.
- Changing your password removes the Telegram link, like your other sessions, and ends an open chat with an agent in Telegram. Connect again afterwards.
- If you sign in through LDAP, each reply or other message checks the directory first: someone no longer in the company's groups cannot comment or chat from Telegram either. If the directory cannot be reached, it goes ahead with your roles as they were.
- If HyperHQ is slow to answer, the bot says the comment may still appear. Look at the task before you send it again.
- Only text works. A photo's caption counts as its text (the photo itself is not used). Photos without a caption and replies to test messages get a short answer from the bot.

Chatting with an agent in Telegram:

- Send `/chat` and press an agent, or name it: `/chat nova`. You can choose agents that are not paused, including your own personal agent. This starts a new chat in HyperHQ with your rights; a chat that was open in Telegram ends.
- While a chat is open, your messages go to the agent, even if another agent is waiting for an answer: reply to that question's notification to answer it. You can also reply to one of the agent's answers.
- Each answer starts with the agent's name and can take a moment. It is plain text; a long one arrives in several messages. After a message from Telegram, and until the agent's process ends, you also get its answers to what you write in the same chat in HyperHQ. Answers after that stay in HyperHQ, until you write from Telegram again. If the agent stops without answering, the bot says so.
- The same limits apply as in HyperHQ. If the agent is paused, a budget is used up or all chat slots are busy, the bot tells you and the message is not delivered. If the bot says something went wrong or HyperHQ did not answer in time, check the chat in HyperHQ before you send the message again.
- If `/chat` starts no chat, a message you wrote before you could see that is not sent to anyone. The bot tells you; choose an agent or send it again.
- The chat stays open until you send `/stop`, even after days or a restart. After a quiet spell only the agent's process ends (10 minutes, unless the agent sets another time); your next message continues the chat. Removing or reconnecting Telegram also ends it. The chat stays in HyperHQ, and so does an answer that comes after `/stop`.
- `/chat` and `/stop` also work as a reply. Other commands are never sent to an agent.
- Chats pass through Telegram's servers, and chats with bots are not end-to-end encrypted. Don't send passwords or other secrets.

What you receive:

- Items addressed to you: tasks for you, reminders, reviews of tasks you created, delivery reviews and handed-over tasks for a department you lead.
- Shared items, as [Inbox](#3-inbox) lists them: approvals, plans and mail drafts go to the department's lead (to the admins without one, and after 24 hours); questions, agent changes and failures go to the admins.
- The same item is sent at most once an hour. The inbox count still rises. An answered question ends that hour, so the agent's next question on the task reaches you at once.

Webhook messages are JSON with `company`, `kind`, `text`, `task_id` and `link`. The header `x-hyperhq-signature: sha256=<hex>` is an HMAC-SHA256 of the body with your secret.

### Set up Telegram and e-mail (the Owner)

Open **System** in the admin block of the navigation (`#/admin/system`). Each part works as soon as you click **Save**:

| Pane | What to enter |
|---|---|
| **Public URL** | The address of this UI, e.g. `https://hyperhq.example.ts.net`. Messages link to tasks with it. |
| **Telegram bot** | The **Bot token** from @BotFather (`123456789:AAE…`). |
| **E-mail (SMTP)** | **Host**, **Port** (usually 587 with STARTTLS, or 465 with implicit TLS), **Username** and **Password** if the server needs a login, **From** (e.g. `HyperHQ <hq@example.org>`). |

- The bot token and the password are stored encrypted and never shown again; the pane only says when they were set. To change one, enter a new one. An empty SMTP **Password** keeps the stored one.
- **Send test to me** sends a test to your own Telegram chat or e-mail address. Add yours under Notifications first.
- **Telegram replies:** this instance polls the bot (`getUpdates`), so no public URL is needed. Only one HyperHQ instance may use a bot token: do not reuse the token elsewhere and do not set a webhook on the bot, or Telegram answers 409 and replies stop (the server log says so).
- **Telegram and LDAP:** a directory person's role is re-synced only at sign-in, so someone removed from the LDAP group can still comment from Telegram until their next sign-in. Remove their Telegram link, or the person, when you take someone out of the group.
- **Remove** turns the channel off for everyone until it is set again; people's chat ids and addresses stay.
- A part that says *Set in hyperhq.toml* comes from the server's config file, which takes precedence. Change it there (see `ops/README.md`).
- Every change is recorded with your name in the instance audit (in `instance.db`; it has no page yet).

---

## 12. What agents can do

### What a run gets

- **A briefing**: the mission and goal chain, the task, the last 10 comments and what to do at the end (set the status), capped at 32 KB. Older comments are fetched with `get_comments`.
- **A task folder.** In a repository project it is the task's own clone. In a folder project the folder is linked in.
- **A `results/` folder** for files meant for people.
- **Its secrets**, as granted (see [Grants](#grants)), and **its skills and connectors**, as listed in its `AGENT.md`.
- **Its memory**, one folder per agent, kept between runs.
- **HyperHQ's tools** over MCP (below). They act as the agent, limited to its run's task, that task's sub-tasks, and tasks it created.

Each run is sandboxed with bubblewrap; only development setups run without it. Concurrency per company (instance defaults): one run per agent, four task runs, two chats.

### Wakes

An agent runs when:

- A task is assigned to it, and its dependencies are done.
- A person comments on its task, or moves the task back to `open`.
- Someone @mentions it on a task.
- A person decides its approval, plan or gate request (no wake while a `manual` run still waits for it).
- A dependency of its task is done, or all sub-tasks of its task are finished.
- It is the reviewer of a task.
- It leads a department and a task lands in that department's inbox. It then assigns the task instead of doing it.
- A routine creates a task for it.
- A failed run is retried.

A `blocked` task only runs again after a person acts (comment, reopen, assignment, decision).

### Tools

| Tool | Purpose | Restrictions |
|---|---|---|
| `get_task` | Read a task: title, description, status, labels, dependencies, sub-tasks, attached documents. | Also in chats. |
| `get_comments` | Read a task's comments, newest first, paged by the id of the oldest comment it has (`before`). | Also in chats. Up to 50 per call. |
| `comment` | Post to a task's thread. | Own task, its sub-tasks or tasks it created. A mentioned agent only in the thread it was mentioned in. |
| `set_status` | Set `in_progress`, `in_review`, `done` or `blocked`. | Same tasks as `comment`. A reviewer may also set `open`. `done` may become `in_review` by the review gate. Not for mentioned agents. |
| `take_over` | Make a `done` task your own and reopen it. | Only for an agent a person mentioned on that `done` task. |
| `set_title` | Give a task a short title: one line, at most 120 characters. The briefing asks for it when the title is only the start of the description (the web form drafts titles that way). | Same tasks as `comment`. Not for mentioned agents. |
| `create_subtask` | Delegate a sub-task, to an agent, a person or another department, with optional dependencies. The agent is woken when all sub-tasks finish. | Not for mentioned agents. With `department` the sub-task goes to another department's inbox. Managers, and anyone handing work to another department, must use `propose_plan` where plan approval is on. Tasks for people may be held for review. |
| `propose_plan` | Propose 1 to 30 sub-tasks at once for approval. A step may name a `department` to hand it over. The run ends; the agent is woken with the decision. | Not for mentioned agents. |
| `list_inbox` | List the tasks waiting in its department's inbox. | Only for the agent that leads a department. |
| `triage` | Give an inbox task to an agent or a person of its department, optionally in one of its projects. | Only the lead agent, only untriaged tasks of its own department. |
| `ask_human` | Ask a person, optionally with 2 to 4 options and a recommended one. With `block`: the run ends, the task is `blocked`, the answer wakes the agent. With `assume`: recorded as an assumption (the recommended option, if there are options). | A mentioned agent only posts the question in the thread. |
| `report` | Set the short report posted to the thread when the run ends. | |
| `send_mail` | Write an e-mail draft. A person sends or discards it. | Not for mentioned agents. Never sends by itself. |
| `request_approval` | Ask the company's approval gate for something risky. The run ends; the agent is woken with the decision. | Not for mentioned agents. Needs a gate. |
| `get_approval` | Read the state of its gate request, and the credential once approved. The credential is written to a file only this run can read. | Own requests on its task only. |
| `read_knowledge` | Read documents: one page by id or title, search, or list all. | Also in chats. Not when documents are off. |
| `write_knowledge` | Create or update a document, found by title the same way `read_knowledge` finds it (the project's page, else the company's). New pages belong to the task's project and are attached to the task. Updates need `base_revision`. | Only pages of its task's project or company-wide pages. Not for mentioned agents. |
| `propose_agent_change` | Propose a new `AGENT.md` for itself or a direct report, or a new agent under a name no agent has. | A change is applied directly only with `may_edit_agents`, for itself or a direct report, and when it gives nothing the agent lacks. Otherwise a person decides. A new agent is always a person's decision (inbox: **New agent**, **Create**); it starts in the proposer's department and may not get a permission, secret, connector or limit the proposer lacks, or a looser `permission_mode`. |
| `approve` | Internal: the CLI's permission prompts. Creates approval cards. | Not for agents to call. In chats it always denies. |
| `pre_tool_use`, `permission_denied` | Internal: CLI hooks that hand out a person's decision and turn an auto mode block into a card. | Hidden from agents. Do nothing in chats, mention, review and triage runs. |

In a chat, only `get_task`, `get_comments` and `read_knowledge` work.

---

## 13. Limits and known shortcuts

### Things with no button

These exist only in the API or the admin CLI, or not at all:

- Listing past chats.
- Restoring an old document revision.
- Deleting a skill or editing a skill's extra files.
- Removing the Nextcloud configuration.
- Disabling a login, or linking a local login to LDAP (`PATCH /api/users/<id>`, the Owner).
- Setting an agent as reviewer for a single project (the project setting offers **none** and **human**).
- Owners changing or pausing their own personal agents (needs an admin).
- Pinning the CLI version (admin CLI).

The UI shows some buttons to people who may not use them. The action then fails with "not allowed".

### Known shortcuts in the code

| Where | Limit |
|---|---|
| Agent rights | The `may_*` rules match command prefixes. A script can get around them. The real locks for the top risks are in the credentials: no merge token without `may_merge`, no mail without a person. Pushing has no lock of its own: `may_push` is only the command rule, so a script can push if a token or SSH key the run has allows it. |
| Plan approval | Sub-tasks of an approved plan are created one by one. If one fails midway, the earlier ones stay, and a note goes into the thread. |
| Markdown | Pages, result previews, comments and chats render headings, lists (nested by indent), tables, code, bold, italic, links and quotes; no images or HTML. |
| Result listing | If an agent swaps a folder for a link while the list is built, the list may show names from elsewhere. File contents are never read through links. |
| Worker restart | Left-over CLI processes are killed by process group. In rare cases a reused process id could be hit; under systemd this does not happen. |

### Other limits

- A yes on an approval card holds for 24 hours, for a command or a file edit only once. After that the same action asks again.
- `rm` of a critical path (such as `/` or the home folder) is a check of the CLI that no hook can approve: its card is information only, and Allow does not make it run. This comes from the CLI's documentation and is untested.
- Agents are not told whether a mail draft was sent.
- Task folders are removed 14 days after `done` or `cancelled`; run protocols after 60 days. Results stay.
- Result files above 64 MB are not served.
- Files attached to tasks stay until a person removes them; they are not found by search.
