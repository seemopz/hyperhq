// The JSON API of the front. The session cookie authenticates; mutating calls are JSON, or a
// file's raw bytes on PUT, so the front's CSRF rule accepts them.

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

/// `keepalive`: the request outlives the page (a small body sent on pagehide).
export async function api<T>(method: string, path: string, body?: unknown, keepalive = false): Promise<T> {
  // A file goes as it is.
  const raw = body instanceof Blob;
  const res = await fetch(path, {
    method,
    headers: { "content-type": raw ? "application/octet-stream" : "application/json" },
    body: body === undefined ? undefined : raw ? body : JSON.stringify(body),
    credentials: "same-origin",
    keepalive,
  });
  if (newVersion(res.headers.get("x-hyperhq-version"))) window.dispatchEvent(new Event(NEW_VERSION));
  const text = await res.text();
  let data: unknown = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (!res.ok) {
    // The session ended (expired, or logged out elsewhere): the app asks for a login over the page.
    if (res.status === 401 && !path.startsWith("/auth/")) window.dispatchEvent(new Event(SESSION_ENDED));
    const fromBody = data && typeof data === "object" && "error" in data ? String((data as { error: unknown }).error) : "";
    const msg = fromBody || (res.status === 403 ? "not allowed" : `request failed (${res.status})`);
    throw new ApiError(res.status, msg);
  }
  return data as T;
}

export const SESSION_ENDED = "hyperhq:session-ended";

/// The server was updated while this tab runs the bundle it loaded before: the app offers a reload.
export const NEW_VERSION = "hyperhq:new-version";
let firstVersion: string | null = null;
let announced = false;

/// True once, for the first answer whose `x-hyperhq-version` differs from the first one this tab saw.
/// A missing header (an error before the proxy, an older server) never counts.
/// shortcut: a tab loaded between `hyperhq-update`'s binary swap and its web swap (seconds) keeps the
/// old bundle unflagged; compare against a build-time version if that ever matters.
export function newVersion(v: string | null): boolean {
  if (!v) return false;
  firstVersion ??= v;
  if (v === firstVersion || announced) return false;
  announced = true;
  return true;
}

/// A text file, never parsed as JSON. A failed load throws, so an error page never ends up in an
/// editor where saving would write it back over the file.
export async function apiText(path: string): Promise<string> {
  const res = await fetch(path, { credentials: "same-origin" });
  if (res.status === 401) window.dispatchEvent(new Event(SESSION_ENDED));
  if (!res.ok) throw new ApiError(res.status, res.status === 403 ? "not allowed" : `request failed (${res.status})`);
  return res.text();
}

/// Shorthand for the company's API.
export const co = (method: string, path: string, body?: unknown, keepalive?: boolean) => api<any>(method, `/api/company${path}`, body, keepalive);

export interface User {
  id: string;
  username: string;
  email: string;
  name: string;
  instance_admin: boolean;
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
  department_id: string;
  /// Waits in its department's inbox for someone to assign it.
  triage: boolean;
  /// Unfinished tasks the reader sees that wait on this one; only in the list (`GET /tasks`).
  blocks?: string[];
  /// Newest activity (edit, status change or comment); only in the list.
  activity_ms?: number;
  /// The reader, a person, has not seen the newest activity yet; only in the list.
  unread?: boolean;
}

/// One hit of the company-wide search (`GET /search`).
export interface SearchHit {
  /// The task, comment or document id; for a result file, its path.
  id: string;
  task_id: string | null;
  /// The task's or document's title.
  title: string;
  status: string | null;
  /// Text around the match; the match sits between \u0002 and \u0003.
  snippet: string;
}

export interface SearchHits { tasks: SearchHit[]; comments: SearchHit[]; documents: SearchHit[]; results: SearchHit[] }

export interface Department {
  id: string;
  name: string;
  description: string;
  lead_user_id: string | null;
  lead_agent_id: string | null;
  members: string[];
  created_ms: number;
  /// Task runs of the department that may run at once; null: only the global limit.
  run_limit: number | null;
}

export interface Project {
  id: string;
  name: string;
  description: string;
  repo_url: string | null;
  /// Secret whose token the worker uses to clone a private https://github.com/ repository;
  /// null: GITHUB_TOKEN_NO_MERGE, else GITHUB_TOKEN.
  repo_secret: string | null;
  folder: string | null;
  connectors: string[];
  department_id: string;
  /// Set: hidden from lists and pickers; takes no new tasks or routines.
  archived_ms: number | null;
}

export interface Goal {
  id: string;
  title: string;
  description: string;
  parent_goal_id: string | null;
  status: string;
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
  /// Earliest start of a queued run: a retry waits here for its backoff.
  not_before_ms: number;
  /// Set when the run ends.
  tokens: number | null;
  cost_usd: number | null;
  /// A queued run's remote host labels that have no usable host right now.
  waiting_for_hosts?: string[];
  /// A queued run's runner label (`run_on`): such a run waits for that runner.
  waiting_for_runner?: string;
}

/// A running run (`/live`). Run and task are null when the reader may not see them (someone else's chat).
export interface LiveRun {
  agent_id: string;
  kind: "task" | "chat";
  started_ms: number | null;
  run_id: string | null;
  task_id: string | null;
  /// Tokens so far and the last tool call ("Bash(df -h)"); null with the run hidden or before its first event.
  tokens: number | null;
  tool: string | null;
}

/// The running runs, every 5 s.
export const getLive = () => co("GET", "/live") as Promise<LiveRun[]>;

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
  owner_user_id: string | null;
  template: string | null;
  department_id: string;
  /// Seed of the pixel avatar (AGENT.md `avatar`); null: the name is the seed.
  avatar: string | null;
  /// Assigned a task in status blocked: it waits on someone. Only the agent list sends it.
  blocked?: boolean;
}

export interface InboxItem {
  id: string;
  kind: string;
  /// Null: shared with everyone who may act on it.
  user_id: string | null;
  task_id: string | null;
  /// The agent whose run raised it; null for items from people or the system.
  agent_id: string | null;
  message: string;
  count: number;
  updated_ms: number;
  /// A question's options; null when it is open-ended.
  choices: Choices | null;
}

/// `recommended` is the index of the option the agent would take.
export interface Choices { recommended: number; options: { label: string; consequence: string | null }[] }

export interface Member {
  user_id: string;
  name: string;
  role: string;
  reports_to: string | null;
}

export interface Share {
  kind: "department" | "project" | "user";
  id: string;
}

/// A person's note: private until shared; agents never see one.
export interface Note {
  id: string;
  author_id: string;
  author: string;
  body: string;
  task_id: string | null;
  updated_ms: number;
  /// You wrote it: only then `shares` is filled and you may change it.
  own: boolean;
  shares: Share[];
}

export interface DocSummary {
  id: string;
  project_id: string | null;
  title: string;
  revision: number;
  updated_ms: number;
}

export interface Doc extends DocSummary {
  body: string;
  created_ms: number;
}

export interface DocComment {
  id: string;
  revision: number;
  quote: string;
  body: string;
  author_kind: string;
  author_id: string | null;
  created_ms: number;
  resolved_ms: number | null;
}

export interface DocRevision {
  revision: number;
  title: string;
  body?: string;
  author_kind: string;
  author_id: string | null;
  created_ms: number;
}

/// Open comments first; a comment whose passage is gone from the text is outdated.
export function annotate(comments: DocComment[], body: string) {
  return comments
    .map((c) => ({ ...c, outdated: !body.includes(c.quote) }))
    .sort((a, b) => Number(a.resolved_ms !== null) - Number(b.resolved_ms !== null) || a.created_ms - b.created_ms);
}

export interface Template {
  source_id: string;
  source: string;
  path: string;
  name: string | null;
  description: string | null;
  personal: boolean;
}
