import type { Task } from "./api";

export const COLUMNS = ["open", "in_progress", "in_review", "blocked", "done"] as const;

const PRIORITY = { urgent: 0, high: 1, normal: 2, low: 3 } as Record<string, number>;

/// Tasks per board column, in the fixed status order; most urgent first, then newest.
export function groupByStatus(tasks: Task[], showCancelled: boolean): Record<string, Task[]> {
  const cols: Record<string, Task[]> = {};
  for (const c of COLUMNS) cols[c] = [];
  if (showCancelled) cols.cancelled = [];
  for (const t of tasks) cols[t.status]?.push(t);
  for (const list of Object.values(cols)) {
    list.sort((a, b) => (PRIORITY[a.priority] ?? 2) - (PRIORITY[b.priority] ?? 2) || b.updated_ms - a.updated_ms);
  }
  return cols;
}

export const label = (s: string) => s.replace(/_/g, " ");

/// Board filter: every word must match; "@name" the assignee, "#label" a label, other words the title, assignee or labels.
export function matches(t: Task, who: string, q: string): boolean {
  const name = who.toLowerCase();
  const labs = t.labels.map((l) => l.toLowerCase());
  return q.toLowerCase().split(/\s+/).filter(Boolean).every((w) =>
    w[0] === "@" ? name.includes(w.slice(1))
    : w[0] === "#" ? labs.some((l) => l.includes(w.slice(1)))
    : [t.title.toLowerCase(), name, ...labs].some((x) => x.includes(w)));
}

/// Card cursor: column and row on the board.
export interface Cursor { c: number; r: number }

/// The cursor on a card that exists; from an empty or missing column it goes to the first column with cards.
export function clampCursor(sizes: number[], cur: Cursor): Cursor {
  if (!(sizes[cur.c] > 0)) return { c: Math.max(0, sizes.findIndex((n) => n > 0)), r: 0 };
  return { c: cur.c, r: Math.max(0, Math.min(sizes[cur.c] - 1, cur.r)) };
}

/// h/l skip empty columns and stop at the edge; j/k stay inside the column.
export function moveCursor(sizes: number[], cur: Cursor, dc: number, dr: number): Cursor {
  let { c, r } = clampCursor(sizes, cur);
  if (dc) {
    let n = c + dc;
    while (n >= 0 && n < sizes.length && !sizes[n]) n += dc;
    if (n < 0 || n >= sizes.length) return { c, r };
    c = n;
  }
  return { c, r: Math.max(0, Math.min((sizes[c] ?? 0) - 1, r + dr)) };
}

/// "overdue" or "today" for an open task whose due date has come; null otherwise (finished tasks keep the plain date).
export function dueState(t: Task, now = Date.now()): "overdue" | "today" | null {
  if (!t.due_ms || t.status === "done" || t.status === "cancelled") return null;
  const today = new Date(now);
  today.setHours(0, 0, 0, 0);
  if (t.due_ms < +today) return "overdue";
  today.setDate(today.getDate() + 1);
  return t.due_ms < +today ? "today" : null;
}

/// Whether something of `department` shows in a person's default views: their own departments' things, and
/// everything that belongs to no department. With `all`, or for a person in no department: everything.
export const inMine = (department: string | null | undefined, own: string[], all: boolean) =>
  all || own.length === 0 || !department || own.includes(department);

/// A department's inbox: its open tasks that nobody has been given yet, oldest first.
export const untriaged = (tasks: Task[], department: string) =>
  tasks
    .filter((t) => t.triage && t.department_id === department && !["done", "cancelled"].includes(t.status))
    .sort((a, b) => a.created_ms - b.created_ms);

/// How the board shows its tasks: columns per status, or one list.
export type BoardView = "board" | "list";
/// Orders of the list view; "updated" (newest activity first) is the default.
export const SORTS = [["updated", "updated"], ["priority", "priority"], ["status", "status"], ["due", "due"], ["created", "created"]] as [string, string][];

/// A task's newest activity (edit, status change or comment); `updated_ms` where the server sent none.
export const activity = (t: Task) => t.activity_ms ?? t.updated_ms;

const STATUS_ORDER = [...COLUMNS, "cancelled"] as readonly string[];

/// The list view's order; ties go to the newest activity.
export function sortList(tasks: Task[], by: string): Task[] {
  const newest = (a: Task, b: Task) => activity(b) - activity(a);
  const cmp: Record<string, (a: Task, b: Task) => number> = {
    priority: (a, b) => (PRIORITY[a.priority] ?? 2) - (PRIORITY[b.priority] ?? 2),
    status: (a, b) => STATUS_ORDER.indexOf(a.status) - STATUS_ORDER.indexOf(b.status),
    due: (a, b) => (a.due_ms ?? Infinity) - (b.due_ms ?? Infinity) || 0,
    created: (a, b) => b.created_ms - a.created_ms,
  };
  const first = cmp[by] ?? (() => 0);
  return [...tasks].sort((a, b) => first(a, b) || newest(a, b));
}

/// The view and order a person last picked, kept in the browser; the board and "updated" otherwise.
export function loadBoardPrefs(): { view: BoardView; sort: string } {
  try {
    const p = JSON.parse(localStorage.getItem("board-prefs") ?? "{}") as { view?: string; sort?: string };
    return { view: p.view === "list" ? "list" : "board", sort: SORTS.some(([s]) => s === p.sort) ? p.sort! : "updated" };
  } catch {
    return { view: "board", sort: "updated" };
  }
}

export function saveBoardPrefs(p: { view: BoardView; sort: string }) {
  try { localStorage.setItem("board-prefs", JSON.stringify(p)); } catch { /* no storage: the choice lasts for this page */ }
}
