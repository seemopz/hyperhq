# Files on Tasks Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** People attach files to a task; every run of the task can read them.

**Architecture:** Originals live in `companies/<slug>/attachments/<task-id>/`, written only by the
worker. Each task run gets a copy in its private folder (`attachments/`), which is already mounted
locally and already travels to runners. New module `worker/files.rs`; no database table.

**Tech Stack:** Rust (axum), React/TypeScript, vitest. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-02-task-file-upload-design.md`

## Global Constraints

- 16 MiB per file, 32 MiB and 50 files per task.
- Name: one component, no `/` or `\`, no leading `.`, no control characters, 1..=200 bytes.
- Existing name (case-insensitive): 409. Never overwrite.
- Upload: raw `PUT`, `application/octet-stream`. Write rights: `Permission::WriteTasks` on the project.
- No sandbox change, no runner change.
- Colours, fonts, radii only through CSS variables.

## Review Focus

- `Über sicht (1).pdf`: uploads, lists, downloads under that name (Task 2 test, `filename*`).
- Parallel uploads must not pass the total limit or create two names differing in case (lock in `add`, Task 1).
- A name with a newline must not reach the prompt (`valid_name`, Task 1 test).
- Two chosen files with the same name in one form: refused in the browser before a task exists (Task 4 test).
- An empty (0 byte) file is accepted and listed (Task 1 test).

---

### Task 1: Storage (`worker/files.rs`)

**Files:** Create `crates/hyperhq/src/worker/files.rs`; modify `worker/mod.rs` (`mod files;`).

**Produces:**

```rust
pub const MAX_FILE: usize = 16 << 20;
pub const MAX_TOTAL: u64 = 32 << 20;
pub const MAX_COUNT: usize = 50;
pub fn valid_name(name: &str) -> bool;
pub fn dir(layout: &Layout, task_id: &str) -> PathBuf;
pub enum AddError { Name, Exists, TooLarge, Full, Io(std::io::Error) }
pub fn add(layout: &Layout, task_id: &str, name: &str, data: &[u8]) -> Result<(), AddError>;
pub fn remove(layout: &Layout, task_id: &str, name: &str) -> std::io::Result<bool>;
/// Copies the task's files to `to` (created only if there are any); returns their names, sorted.
pub fn copy_into(layout: &Layout, task_id: &str, to: &Path) -> std::io::Result<Vec<String>>;
```

Listing and opening reuse `artifacts::list` and `artifacts::open`. `add` writes
`company_dir/staging/upload-<id>`, then checks limits and renames under one static mutex.

- [ ] Tests: `names_are_one_plain_component` (refuses `""`, `a/b`, `a\b`, `.x`, `..`, `a\nb`, 201 bytes;
  accepts `Über sicht (1).pdf`, 200 bytes), `add_refuses_what_exists_and_what_does_not_fit`
  (`A.txt` after `a.txt` → `Exists`; `MAX_FILE + 1` → `TooLarge`; third file past 32 MiB → `Full`;
  51st file → `Full`; empty file listed; nothing left in `staging/`), `files_survive_cleanup_and_are_copied_for_a_run`
  (`Layout::clean` leaves them; `copy_into` copies; no folder when none; `remove` true then false).
- [ ] Run `cargo test -p hyperhq --lib worker::files` → fails, implement, → passes.
- [ ] Commit `feat(tasks): store files attached to a task`.

### Task 2: People API and CSRF rule

**Files:** Modify `worker/api.rs`, `front.rs` (`csrf_ok`).

**Consumes:** Task 1.

**Produces:** `GET /tasks/{id}/files` → `Vec<artifacts::Entry>`; `GET|PUT|DELETE /tasks/{id}/files/{name}`
(PUT 204; 400 bad name, 409 exists, 413 too large, 409 full); `POST /tasks?start=later`;
`POST /tasks/{id}/start` → 204.

- The `{name}` route gets `DefaultBodyLimit::max(files::MAX_FILE)`.
- `get_artifact`'s body becomes `serve_file(root, path)`, used by both; its disposition adds
  `filename*=UTF-8''<percent-encoded name>`.
- Audit: `task.file_add` `{name, bytes}`, `task.file_remove` `{name}`, `task.start`.
- `create_task_as` keeps its signature; its queueing moves into a helper the handler skips for `start=later`.
- `start`: nothing for a task that has a run or is `done`/`cancelled`; else the agent assignee
  (`assignment`, unless dependencies are open), else for a `triage` task the lead agent when the
  department has no lead person (`triage`).
- `csrf_ok`: `application/octet-stream` passes for `PUT` only; origin rule unchanged.

- [ ] Tests (api.rs): `people_attach_files_to_a_task` (PUT/list/GET/DELETE round trip, umlaut name,
  `%2F` and `.x` → 400, same name → 409, body of `MAX_FILE + 1` → 413, audit rows);
  `only_writers_attach_files` (project right `read`: GET 200, PUT and DELETE 403; stranger 404);
  `a_task_can_be_created_without_starting` (`queued` 0 after `?start=later`, 1 after `/start`,
  still 1 after a second `/start`). Add both GET routes to `READS` (the `{name}` one also to `UNSEEDED`).
- [ ] Test (front.rs): `PUT` + octet-stream + same origin passes; `POST` + octet-stream and a foreign
  origin are 403.
- [ ] Run `cargo test -p hyperhq --lib` → passes.
- [ ] Commit `feat(tasks): upload, list and remove task files`.

### Task 3: Runs see the files

**Files:** Modify `worker/scheduler.rs` (`execute`, after `process_setup`, before the prompt is written).

**Consumes:** `files::copy_into`.

**Produces:** `private/attachments/<name>` and a prompt paragraph naming `place.see(private/attachments)`,
the file names, that they are copies, and that the folder is new in each run.

- [ ] Tests: `a_runner_job_carries_the_tasks_files` (`job["files"]["attachments/a.txt"]` present; decoded
  `prompt.md` contains `/Users/admin/hyperhq/runs/{run}/attachments` and `a.txt`);
  `a_local_run_is_told_about_the_tasks_files` (same check on the local path, through the fake CLI or the
  extracted helper). A task without files gets no paragraph.
- [ ] Run `cargo test -p hyperhq --lib worker::scheduler` → passes.
- [ ] Commit `feat(runs): give each task run the attached files`.

### Task 4: Web

**Files:** Create `web/src/files.ts`, `web/src/files.test.ts`; modify `api.ts` (a `Blob` body is sent
raw as `application/octet-stream`), `views/Task.tsx`, `views/NewTask.tsx`.

**Produces:** `filesProblem(files: {name: string; size: number}[]): string | null`;
`uploadFiles(taskId: string, files: File[]): Promise<void>` (one after another; error names the file);
`fileUrl(base: string, path: string): string`.

- Task page: pane **files** (`FilesPane({id, mayWrite})`) above results; the rows of `Results` become a
  shared component; add and remove controls only with `may_write`; remove asks for confirmation.
- New task: multiple file input; Create disabled while `filesProblem` is set. With files:
  `?start=later`, upload, `/start`. On failure: no start, open the task, toast which file failed.

- [ ] Tests: `filesProblem` for one file over 16 MiB, total over 32 MiB, 51 files, duplicate names
  differing in case, a leading-dot name; `null` for a normal set.
- [ ] Run `pnpm test && pnpm typecheck && pnpm build` → passes.
- [ ] Check in the running app (dev stack): upload, preview, remove, New task with a file.
- [ ] Commit `feat(web): attach files to tasks`.

### Task 5: Docs and final check

**Files:** `docs/manual.md` (Board and tasks, limits), `docs/architecture.md` (folders, routes/modules,
security model, CSRF), `TODO.md` (`- [x] File upload on tasks` under "From the Paperclip comparison"),
spec status line.

- [ ] `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `pnpm test` → all clean.
- [ ] Commit `docs: files on tasks`.
