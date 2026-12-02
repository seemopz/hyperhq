# `hyperhq ui`: read, click and type on a macOS runner (slice S5b)

Status: **approved by the owner (2026-12-02).** Short design for slice S5b of
`2026-11-20-mac-remote-runner-design.md`.

## Why

Agents on a Mac runner can start apps and take screenshots, but cannot operate them: System Events
fails inside the sandbox. The Accessibility API works there, with the launcher's grant
(`docs/spikes/mac-runner-vm.md`).

Limit found on the VM (2026-12-02): a run does not see the apps inside the iOS Simulator on its
own (`docs/spikes/mac-runner-vm.md`). The owner accepted S5b without it: iOS apps are checked with
`xcodebuild test` and screenshots.

Non-goals: drag, scroll, right-click, mouse clicks at coordinates, waiting for elements, a scripting
language, driving anything on the server or on the owner's Mac.

## Commands

Run as `/usr/local/hyperhq/bin/hyperhq ui …` (that folder is not on a run's PATH).

| Command | What it does |
|---|---|
| `ui apps` | Running apps with a user interface: name, bundle id, pid |
| `ui tree <app> [--find TEXT] [--depth N] [--menu]` | The elements of the app's windows (`--menu`: also the menu bar) |
| `ui click <app> <ref>` | The element's press action (`AXPress`); an element without one (a text field) gets the keyboard focus |
| `ui set <app> <ref> <text>` | Focuses the element and replaces its value (`AXValue`) |
| `ui type <app> <text>` | Key events for the text, sent to the app's focused element |
| `ui key <app> <combo>` | One key: `return`, `tab`, `escape`, arrows, `delete`, a letter or digit, with `cmd`, `shift`, `alt`, `ctrl` |

`<app>` is a name, bundle id or pid. Several matches are an error that lists the pids.

## Output

```
Counter (com.example.Counter, pid 812)
0#7c1a      Window "Counter"
0.0#02be      StaticText value="14"
0.1#a3f2      Button "Increment"
0.2#9d40      TextField "Name" value="" focused
```

Roles without the `AX` prefix, indentation by depth, values cut at 80 characters. At most 300 lines;
a cut tree says how many were left out and names `--find` and `--depth`. `--find` matches title,
placeholder, description, identifier and value, ignoring case. Reading stops after 5000 elements, and an app that
does not answer gives up after 5 s.

`click`, `set`, `type` and `key` print one line (`pressed Button "Increment"`). Exit codes: 0 done,
1 failed (message on stderr), 2 wrong usage.

## Addressing

A ref is the element's index path from the application plus four hex digits over its role, title,
description, identifier and placeholder (not its value, which changes while the element stays the
same):
`0.1#a3f2`. Each call is a new process, so the path is walked again. If the element there does not
match the digits, nothing happens and the error says to run `ui tree` again.

Limit: two elements with the same role and labels that swap places keep their refs.

## Build

- `mac/ui/main.swift`, built to `hyperhq-ui` like `mac/procs`. No new dependency; `unsafe` stays
  forbidden in Rust.
- `hyperhq ui …` runs the `hyperhq-ui` next to its own binary and passes everything through.
- `scripts/package-macos.sh` adds the binary; `hyperhq mac setup` (S6) installs it, root-owned.
- The launcher does not change, so its grants stay.
- `MAC_NOTE` describes the commands.

## Approaches

How to reach the Accessibility API:

1. **Swift helper (chosen).** Same pattern as `hyperhq-procs`. Costs one more
   binary in the package.
2. A Rust crate with bindings. One binary, but a new dependency that does the `unsafe` calls.
3. `osascript -l JavaScript` with the Objective-C bridge. No build step, but the C calls with out
   parameters are fragile there.

How to address elements:

1. **Path plus label digits (chosen).** One short string, stateless, fails when the
   interface changed.
2. Selectors (`--role Button --title Increment --nth 2`). Survives layout changes, but elements
   without a title need counting, and the command line grows.
3. Numbers from the last `tree`, kept in a file. Shortest, but stale state decides what gets clicked.

## Security

No new power for a run: the Accessibility API already works in its sandbox, so a program it compiles
can do the same. That includes driving apps outside the sandbox (the known `open` limit of the main
design). No list of forbidden apps: it would not hold. Typed and set text appears in the run's log,
so it is no way to enter secrets.

## Testing

- CI and a developer's Mac: a test build of the helper checks refs, tree formatting and key parsing
  on a made-up tree. The real binary is only called for usage errors and for an app that does not
  exist, so no test touches the developer's apps.
- On `hq-ios`, with the owner's OK: inside a real sandboxed run under the launcher (a script stands
  in for the CLI), done 2026-12-02. Key events arrive; results in `docs/spikes/mac-runner-vm.md`.
