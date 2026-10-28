// The JSON API of the front. The session cookie authenticates; mutating calls are JSON so the
// front's CSRF rule accepts them.

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

export async function api<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(path, {
    method,
    headers: { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    credentials: "same-origin",
  });
  const text = await res.text();
  let data: unknown = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (!res.ok) {
    const fromBody = data && typeof data === "object" && "error" in data ? String((data as { error: unknown }).error) : "";
    const msg = fromBody || (res.status === 403 ? "not allowed" : `request failed (${res.status})`);
    throw new ApiError(res.status, msg);
  }
  return data as T;
}

/// Shorthand for a company's API.
export const co = (slug: string) => (method: string, path: string, body?: unknown) =>
  api<any>(method, `/api/companies/${encodeURIComponent(slug)}${path}`, body);

export interface User {
  id: string;
  email: string;
  name: string;
  instance_admin: boolean;
}

export interface Company {
  slug: string;
  role: string;
  reachable: boolean;
}

export interface Task {
  id: string;
  title: string;
  description: string;
  status: string;
  assignee_agent_id: string | null;
  assignee_user_id: string | null;
  held: boolean;
  project_id: string | null;
  goal_id: string | null;
  parent_task_id: string | null;
  labels: string[];
  priority: string;
  due_ms: number | null;
  created_ms: number;
  updated_ms: number;
}

export interface Comment {
  id: string;
  author_kind: string;
  author_id: string | null;
  body: string;
  created_ms: number;
}

export interface Run {
  id: string;
  agent_id: string;
  status: string;
  trigger: string;
  outcome: string | null;
  outcome_detail: string | null;
  report: string | null;
  started_ms: number | null;
  ended_ms: number | null;
  created_ms: number;
  attempt: number;
}

export interface Agent {
  id: string;
  name: string;
  model: string;
  effort: string;
  title: string | null;
  role: string | null;
  reports_to: string | null;
  description: string;
  paused: boolean;
}

export interface InboxItem {
  id: string;
  kind: string;
  task_id: string | null;
  message: string;
  count: number;
  updated_ms: number;
}

export interface Member {
  user_id: string;
  name: string;
  role: string;
  reports_to: string | null;
}
