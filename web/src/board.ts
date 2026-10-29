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
