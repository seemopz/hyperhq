# Files on tasks (design)

2026-12-02. Status: approved.

## Intent

People can attach files (PDF, spreadsheet, screenshot, log) to a task, and the agents working on
it can read them. Today people can only attach wiki documents; **Results** holds only what agents
produced.

## Scope

**Goals**

- Upload on the task page and in the **New task** form.
- List, preview, download and remove on the task page, in a **files** list separate from **results**.
- Every run of the task sees the files: local, macOS runner, and runs that use SSH hosts.

**Not in this change:** search by file name, sub-tasks inheriting a parent's files, uploads by
agents or service keys, folders, replacing a file in place, automatic deletion.

## Design

### Storage

`companies/<slug>/attachments/<task-id>/<name>`, written only by the worker. No run mounts it, so
agents cannot change or delete an original. It is outside the task folder, so the 14-day cleanup
does not touch it and needs no change. Files stay until a person removes them.

The folder itself is the list. Who added or removed a file is in the audit log
(`task.file_add`, `task.file_remove`). No database table.

### API

| Route | Who | What |
|---|---|---|
| `GET /tasks/{id}/files` | sees the task | name, bytes, modified |
| `GET /tasks/{id}/files/{name}` | sees the task | same headers and preview rules as result files |
| `PUT /tasks/{id}/files/{name}` | writes tasks in the project | raw bytes, `application/octet-stream` |
| `DELETE /tasks/{id}/files/{name}` | writes tasks in the project | removes the file |

An upload is written to a temporary file in `companies/<slug>/staging/` and renamed into the task's
folder, so a broken or crashed upload is never listed or copied into a run.

**Security change (boundary A).** The front refuses cookie writes that are not JSON. It will also
accept `application/octet-stream` on `PUT`. A cross-site page cannot send that without a CORS
preflight, which the server never grants, and the origin check stays.

### Limits and names

- 16 MiB per file (what the front lets through), 32 MiB and 50 files per task. The total is bounded
  because a runner gets all files inside one job response (about 43 MiB as base64): the runner gives
  that fetch 60 s including the download (about 6 Mbit/s needed) and retries a failed one, and the
  server keeps the job in memory while the run is live.
- A name is one plain component: no `/` or `\`, no leading `.`, no control characters, at most
  200 bytes.
- A name that exists is refused (409), also when only upper/lower case differs (macOS runners
  treat those as one file).

### What agents see

At the start of each task run the files are copied into the run's private folder,
`attachments/`, and the prompt names that folder and the files. The copies disappear with the run,
so the prompt also says the folder is new in each run (a resumed session remembers the old path).

- Local sandbox: the private folder is already mounted. No sandbox change.
- Runner: the private folder already travels with the job. No runner change, old runners work.
- SSH hosts: the CLI runs on the server; the agent copies a file over itself if it needs to.

A file added while a run is active is seen from the next run on. An upload wakes nobody; comment
to wake the agent. Chats see no task files.

### New task form

A task with an agent assignee starts at once, so the files must be there first:

1. `POST /tasks?start=later` creates the task and queues no run.
2. The page uploads the files.
3. `POST /tasks/{id}/start` queues what creation would have queued (the assignee, or the lead of
   the department inbox). It does nothing if the task already has a run or waits for dependencies.

Without files the form behaves as today. If an upload fails, the task is not started: the page
opens it and says which file is missing; add it there, then click **Start the agent** (it calls step
3; a comment would not wake the lead of a department inbox).

**Known limit:** if the tab closes between steps 1 and 3, the task stays assigned with no run and
no notice. A comment starts an assignee; a task in a department inbox needs an assignee.

### Web

A **files** pane on the task page: add (several at once), list, preview, download, remove. It
reuses the rows of the results pane. The size limit is checked in the browser too.

## Approaches considered

**Where the files live**

1. Outside the task folder, copied per run. **Picked:** agents cannot touch originals, cleanup
   and runners need no change. Cost: a copy per run.
2. In `results/`. Rejected: agents can overwrite inputs, and a runner re-uploads `results/` after
   each run, so removed files come back.
3. A sibling folder in the task folder. Rejected: needs copy and restore around cleanup, a new
   transfer to runners, and link-safe deletion in a folder agents write.

**How the bytes arrive**

1. Raw `PUT`. **Picked:** no new dependency, no encoding overhead.
2. Multipart. Needs an axum feature, a new dependency tree, and the same CSRF change.
3. Base64 parts in JSON. No CSRF change, but chunking code on both sides.

## Left to the builder

Module placement, wording of errors and the prompt note, and the tests: names, limits, rights,
CSRF rule, the copy into local and runner runs, cleanup leaving files alone, deferred start.
Docs (the manual also says files are never deleted automatically): `docs/manual.md` (Board and tasks), `docs/architecture.md` (folders, security model),
`TODO.md` ("File upload on tasks" under "From the Paperclip comparison").
