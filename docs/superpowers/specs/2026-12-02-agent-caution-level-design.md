# Agent permission mode

Status: approved by the owner, 2026-12-02. Core mechanisms checked against the real CLI (see "Spike results").

## Intent

Per agent, choose how much it may do without a person: ask for everything, let Claude's auto mode
decide and ask when it blocks, or do everything.

## Today

- The CLI always runs with `--permission-mode auto` (`adapter/claude.rs`).
- `may_*` rights become `deny`/`ask` rules (`agents::permission_rules`). Only `ask` rules and the
  CLI's own prompts produce an approval card (`mcp::approve`).
- A block by auto mode's classifier produces no card: the agent gets the reason and goes on. Only
  after 3 blocks in a row or 20 in total does the CLI fall back to prompting (that this reaches
  our permission tool is inferred).
- An approval ends the run. The woken run passes only if agent, tool and the full input hash
  identically (Bash includes the free-text `description`), and the wake note does not contain the
  input. `session: resume` does not help: the stopped run ends as `waiting_human`. Read from code,
  not observed.

## Goals

- One setting per agent with three values: **manual**, **auto**, **bypass**.
- Auto: every classifier block creates a card; after Allow the action runs.
- Manual: nothing changes files, runs a non-read-only command or leaves the machine without a yes.
- Bypass: no prompts and no classifier.

## Non-goals

- Per-tool connector permissions (own TODO item).
- A company or project wide setting.
- Custom classifier rules (`autoMode`) per agent. Possible later through the same settings file.
- Cards from chats and mention runs (`approve` stays deny there).

## Anti-goals

- An agent must not be able to loosen its own mode.
- A yes must not cover more than what the card showed.

## Approaches

| | What | Trade-off | |
|---|---|---|---|
| A | `careful` flag plus UI presets, auto mode otherwise untouched | No card on a block, no bypass | rejected by the owner |
| B | Stricter `autoMode` rules instead of manual | Still the classifier deciding, never "ask for everything" | rejected |
| C | Field `permission_mode` mapped to the CLI's modes, plus hooks for blocks and passes | Two new hooks | **chosen** |

## Design

### 1. Setting

AGENT.md field `permission_mode: auto | manual | bypass`, default `auto`. A `Front` field copied
into `AgentConfig` (like `ask_human`) and carried in `RunSpec`. UI: segmented control **Permission
mode** in the pane "allowed without asking" (`web/src/views/AgentEditor.tsx`). `ask_human` stays a
separate setting.

| Mode | CLI flag | `may_*` rules | Cards |
|---|---|---|---|
| manual | `--permission-mode manual` | `deny` and `ask` as today | every prompt of the CLI |
| auto | `--permission-mode auto` | as today | `ask` rules and classifier blocks |
| bypass | `--permission-mode bypassPermissions` | `deny` only, no `ask` rules | none expected |

Remote runner jobs build their arguments from the same adapter, so they follow.

### 2. A classifier block becomes a card (auto)

1. The run's `settings.json` gets a `PermissionDenied` hook (`mcp_tool` on the `hyperhq` server).
2. HyperHQ creates an approval card with tool, input and reason, blocks the task and ends the run
   (`waiting_human`), as an `ask` rule does today.
3. Denials without a verdict (reason starts with `Auto mode could not evaluate this action` or
   `Classifier unavailable`) create no card, and the hook
   does nothing in chats and mention runs.

### 3. Manual: waiting

1. `approve` records the waiting run on the approval (new column, migration) and waits up to
   `sudo::WAIT` (240 s) while the run stays alive.
2. Decided in time: `approve` answers the CLI; `decide_approval` queues no wake (as `sudo::waiting`).
3. Not decided: in one transaction clear the waiting run, block the task, stop the run
   (`sudo::park`).

### 4. After a late yes (all modes): one pass

- A run that starts with decisions that still apply gets a `PreToolUse` hook (`mcp_tool`, all tools); other
  runs do not, so they pay no extra round trip per tool call. It receives the tool name and the full
  input. If an allowance of this agent and task matches, it answers `allow` with the
  **stored** input as `updatedInput`; for a denied call it answers `deny` with the person's reason;
  otherwise it answers nothing. The `allow` overrides both the classifier and manual mode, so only
  what the person saw runs.
- Match: Bash on `command`, `run_in_background`, `timeout` (`description` ignored). Edit, Write,
  NotebookEdit on the file path. Others on the whole input.
- A decision, yes or no, holds 24 h. A Bash yes and a file tool's decision are used once; a Bash no
  and the decisions of other tools may be used again. A file yes the woken run did not use ends with
  that run (kept if it fails and is retried).
- A hook HyperHQ cannot answer denies the call: the CLI would run it otherwise.
- The wake note lists the decided, unused calls: tool plus command or file path. If the stored input
  replaces a different one, the agent is not told by the CLI, so the note says to re-read the file.
- The hook must not answer in chats and mention runs.
- `ask` rules win over the hook: such a call still reaches `approve`, with the hook's stored input.
  So `approve` uses the same matching function as the hook (replacing today's exact-input hash), and
  a yes the hook spent stays available to the prompt of the same call (`tool_use_id`).
  `deny` rules also win and stay final.
- No `allow` rules are written for approvals.

### 5. Safety

- `mcp__hyperhq__*` is allowed, so the two hook tools are put in `deny`: the model cannot see them,
  hooks can still call them (tested). The card always shows the exact input that would run.
- `grants_beyond` orders manual < auto < bypass: moving up, or editing an agent in a higher mode
  than the editor's own, is widening.
- Bypass leaves only the sandbox, the `deny` rules and credentials as limits. The agent page says so
  next to the choice, including that remote `hosts` are not sandboxed.
- Bypass drops the `ask` rules: force push (with `may_push`), `rm -r`, restarts and shell mail run
  unasked. Plan approval, mail drafts, gates and `request_sudo` still apply.
- The mask over `.claude/` is what keeps a repository's hooks out; a test must pin it.
- Bypass needs a sandboxed run (bubblewrap, or the Mac runner's Seatbelt profile). With
  `sandbox = "off"`, or on a runner that reports no sandbox, the agent runs as `auto` and a notice
  says so.
- Templates for personal agents may not carry `bypass`.
- Chats, mention, review and triage runs of a `bypass` agent run in `auto`: nothing there may run
  unasked, and a reviewer would otherwise run another agent's code unchecked.

### 6. Docs and tests

`docs/manual.md`, `docs/architecture.md`; inbox card shows the classifier's reason and, for file
tools, path and old/new text. Tests: adapter arguments and rules per mode, widening, hook report
creates a card, no card without a verdict, woken run gets the pass, wait and park, stored input.

## Spike results (2026-12-02, CLI 2.1.312, macOS, `claude-haiku-5-5`)

Confirmed (each case ran once):

- Hooks in the `--settings` file load under `--setting-sources project`. `PermissionDenied` fires in
  `-p` for a classifier block; both `command` and `mcp_tool` handlers work, the latter with a server
  from `--mcp-config`.
- A `PreToolUse` `allow` lets a Bash call run that the classifier blocked without the hook, compound
  commands included. An exact `allow` rule works for a simple command but not for a compound one.
- Against a `PreToolUse` `allow`, an `ask` rule still prompts (the permission tool gets the hook's
  input) and a `deny` rule still refuses.
- A `PreToolUse` `deny` refuses the call and the agent sees the reason. `bypassPermissions` starts in
  `-p` (macOS, non-root, all tools off).
- The permission tool may take 240 s to answer; the call then runs (local, one case).
- The classifier's denial text tells the agent it may try other tools, so ending the run on the first
  block matters.
- `updatedInput` is executed: from the permission tool (Bash, Write, Edit) and from an `mcp_tool`
  `PreToolUse` hook (Bash, Write). `${tool_input}` arrives as a JSON string.
- For a call an `ask` rule prompts for, the `PreToolUse` hook (`${tool_use_id}`) and the permission
  tool receive the same `tool_use_id`.
- `manual`: Write, Edit, non-read-only Bash, WebFetch and connector tools reach the permission tool;
  `ls`, `cat` and file reads do not. The stream reports the mode as `default`.
- The repository's `permissions.allow` was ignored because the folder was untrusted (the spike used
  the real home config).
- **The repository's `.claude/settings.json` hooks do run**, and a `PreToolUse` `allow` there lifts
  both the classifier and manual mode. The sandbox already masks `.claude/` in the working folders
  (`sandbox_plan`, `runner/job.rs`); with `sandbox = "off"` nothing does.

Still open: `bypass` inside the Linux sandbox (not run on an unsandboxed Mac); Linux and remote
runner behaviour in general; hook pass for Edit, web and connector tools; protected paths; the
silence timer during a wait.

## Known limits

- Per the docs no hook approves a critical-path `rm`; such a card is information only.
- Bypass still prompts for a few things no mode auto-approves (critical-path `rm`).
- Manual means many cards; read-only commands and file reads stay free (the CLI's built-in list).
- Telegram gets buttons only for inputs up to 300 characters.

## Calls made without the owner

- Bypass keeps the `deny` rules (`may_push`, `may_merge`): they are abilities, not questions.
- The first classifier block ends the run; the agent does not try a way around it first.
  Changed 2026-12-17 by the owner: the block files the card and the run goes on; the prompt tells
  the agent not to reach the same thing another way, and an undecided card blocks a task the run
  left open (`approvals::settle_blocks`). Ending every run on the first block left too much to people.
- Manual and auto stay available without a sandbox, although a repository hook could lift them there.
  That is `sandbox = "off"` (needs `dev = true`) or a runner with `--no-sandbox` (tests).
- Allow is offered for every classifier verdict, `Data Exfiltration` included.
- Bypass is not available without a sandbox.

## Left to the builder

Wording in the UI, how parallel prompts of one run share the wait.
