# Archive and delete projects

Status: draft, awaiting approval.

## Intent

A project cannot be removed today: there is no API route and no button. Company admins get three
choices: archive, delete and keep the contents, delete everything.

## Behaviour

All three need `ManageCompany` (a department lead is not enough) and write an audit entry.

| | Archive | Delete, keep contents | Delete everything |
|---|---|---|---|
| Project row | hidden, reversible | removed | removed |
| Tasks, comments, documents | unchanged | stay, without a project | removed |
| Routines | paused | stay, paused, without a project | removed |
| Rights, settings, grants, budget, note shares, mirror mappings | kept | removed | removed |
| Token and cost history | kept | kept | kept (see below) |

- **Archived:** gone from the project list and all pickers (also for agents), no new tasks or
  routines in it. Existing tasks continue. "Show archived" lists it with Unarchive and Delete.
  Unarchive leaves routines paused. The name stays taken.
- **Delete (both modes):** refused while a run of the project is running. A queued run (never
  started, no cost) does not refuse: it waits on with a kept task and is dropped with a deleted one
  (decided 2026-12-06). "Everything" is also refused while a task waits for a gate, holds its
  credential or has a mail being sent. While the delete runs, no run starts, no task folder is
  cleaned up and no Nextcloud pass runs.
- **Keep contents:** a document whose title already exists company-wide gets the suffix
  ` (<project name>)`. Without project rights the contents may become visible to more people; the
  confirm dialog says so.
- **Everything:** also removes run transcripts and reports, inbox entries, plans, gates, mail drafts
  and the task files on the server. The `runs` rows stay as bare numbers (agent, department, model,
  tokens, cost, times), so monthly budgets and company totals do not change. Links from other
  projects (sub-tasks, dependencies, attached documents) are cut; those tasks stay. Only what the
  removed tasks own is deleted: a task moved out earlier keeps its results, and the bare
  repository stays while a task's clone borrows its objects.
- **Never touched:** the git repository, the server folder, anything already in Nextcloud, the audit
  log.

## UI

A "Remove project" block at the bottom of the project's edit popup with the three actions. Both
delete actions ask the user to type the project name.

## Approaches

1. **`archived_ms` column plus explicit deletes in one transaction** (chosen): one new migration,
   every dependent table visible in one place.
2. `ON DELETE CASCADE` on all references: needs most tables rebuilt, and rows without a foreign key
   (settings, budgets, grants, note shares) would still need explicit deletes.

## Verification

One test per mode on a project that has one of every dependent: `PRAGMA foreign_key_check` is empty,
no row refers to the project id, cost totals are unchanged.

## Left to the builder

Route shapes, module layout, wording.
