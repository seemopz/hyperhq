import type { Agent, Department, Goal, Project } from "../../api";

// Shapes of the company API the views read, and the pure helpers behind them (tested in Company.test.ts).

export interface CompanySettings { company: Record<string, string>; projects: { key: string; project_id: string; value: string }[] }
export interface Member { user_id: string; name: string; role: string; reports_to: string | null }
export interface InstanceUser { id: string; username: string; email: string; name: string; instance_admin: boolean; disabled: boolean; directory: boolean; directory_missing: boolean }
export interface Secret { name: string; updated_ms: number; updated_by: string }
export interface Key { id: string; name: string; scopes: string[]; created_ms: number; last_used_ms: number | null; revoked_ms: number | null }
export interface Gate { name: string; url: string; token_secret: string }
/// Admins get the whole connector; others only name and kind.
/// A remote host (`GET /hosts`); address, keys and the probe's error only for admins.
export interface Host {
  name: string;
  labels: string[];
  paused: boolean;
  max_runs: number;
  status: "pending" | "unknown" | "ok" | "down";
  checked_ms: number | null;
  last_ok_ms: number | null;
  error?: string | null;
  in_use: number;
  target?: string | null;
  port?: number;
  host_keys?: string[];
  public_key?: string | null;
}
export interface Connector { name: string; kind: string; command?: string | null; args?: string[]; env?: Record<string, string>; url?: string | null; headers?: Record<string, string> }
/// A secret or connector (`kind`) given to a `scope`: everyone ("company", secrets only), a department,
/// a project (connectors only) or an agent (secrets only).
export interface Grant { scope: string; scope_id: string; kind: string; name: string }
export interface Routine {
  id: string;
  name: string;
  cron: string | null;
  task_title: string;
  task_description: string;
  assignee_agent_id: string | null;
  project_id: string | null;
  overlap: string;
  webhook: boolean;
  enabled: boolean;
  next_fire_ms: number | null;
  last_fired_ms: number | null;
  department_id: string;
  pass_body: boolean;
}
export interface AuditEntry { seq: number; ts_ms: number; actor_kind: string; actor_id: string; action: string; target: string; detail: unknown }

export type Settled<T> = { ok: T | null; err: string | null };
/// A request's value or its error: sections the caller may not see show the API's "not allowed" instead of disappearing.
export const settle = <T,>(p: Promise<T>): Promise<Settled<T>> =>
  p.then((v) => ({ ok: v, err: null })).catch((e) => ({ ok: null, err: String(e?.message ?? e) }));

export const GOAL_STATES = ["active", "achieved", "dropped"] as const;

/// Goals as a tree in text: sub-goals under their parent with ├─ └─. A goal whose parent is filtered out is a root.
export function goalTree(goals: Goal[], filter: string): { goal: Goal; prefix: string }[] {
  const shown = goals.filter((g) => filter === "all" || g.status === filter);
  const ids = new Set(shown.map((g) => g.id));
  const out: { goal: Goal; prefix: string }[] = [];
  const seen = new Set<string>();
  const walk = (list: Goal[], prefix: string, top: boolean) =>
    list.forEach((g, i) => {
      if (seen.has(g.id)) return; // a cycle in stored data must not loop
      seen.add(g.id);
      const last = i === list.length - 1;
      out.push({ goal: g, prefix: top ? "" : prefix + (last ? "└─ " : "├─ ") });
      walk(shown.filter((k) => k.parent_goal_id === g.id), top ? "" : prefix + (last ? "   " : "│  "), false);
    });
  walk(shown.filter((g) => !g.parent_goal_id || !ids.has(g.parent_goal_id)), "", true);
  // Goals in a parent cycle have no root: they still show, each unreached one as a root.
  shown.forEach((g) => { if (!seen.has(g.id)) walk([g], "", true); });
  return out;
}

/// Ids of all goals below `id`: never offered as its parent, so no cycle can be made.
export function descendants(goals: Goal[], id: string): Set<string> {
  const out = new Set<string>();
  const add = (p: string) => goals.forEach((g) => {
    if (g.parent_goal_id === p && !out.has(g.id)) {
      out.add(g.id);
      add(g.id);
    }
  });
  add(id);
  return out;
}

const DAYS = ["Sundays", "Mondays", "Tuesdays", "Wednesdays", "Thursdays", "Fridays", "Saturdays"];
// shortcut: reads only cron with a fixed minute and hour and month "*" (day of month, or a weekday list); others stay raw cron.
/// A schedule in words ("weekdays at 07:00"), or "" when the pattern is not one of the simple ones.
export function cronText(cron: string | null | undefined): string {
  const f = (cron ?? "").trim().split(/\s+/);
  if (f.length !== 5 || !/^\d+$/.test(f[0]) || !/^\d+$/.test(f[1]) || f[3] !== "*" || +f[0] > 59 || +f[1] > 23) return "";
  const [mi, h, dom, , dow] = f;
  const at = `at ${h.padStart(2, "0")}:${mi.padStart(2, "0")}`;
  if (dom !== "*") return dow === "*" && /^\d+$/.test(dom) && +dom >= 1 && +dom <= 31 ? `monthly on day ${+dom} ${at}` : "";
  if (dow === "*") return `every day ${at}`;
  if (dow === "1-5") return `weekdays ${at}`;
  if (!/^[0-7](,[0-7])*$/.test(dow)) return "";
  return `${dow.split(",").map((d) => DAYS[+d % 7]).join(", ")} ${at}`;
}

/// The secrets a connector needs: "secret:NAME" or "Bearer secret:NAME" values in its env or headers.
/// GITHUB_TOKEN also needs its merge-less twin: agents without may_merge get that one.
export const connectorSecrets = (k: Connector) =>
  Object.values({ ...k.env, ...k.headers }).filter((v) => typeof v === "string" && /^(Bearer )?secret:/.test(v))
    .map((v) => v.replace(/^(Bearer )?secret:/, "")).flatMap((n) => (n === "GITHUB_TOKEN" ? [n, "GITHUB_TOKEN_NO_MERGE"] : [n]));

/// Names of the secrets or connectors (`kind`) granted to one department or project.
export const grantsOf = (grants: Grant[], scope: string, id: string, kind: string) =>
  grants.filter((g) => g.scope === scope && g.scope_id === id && g.kind === kind).map((g) => g.name);

/// Who points to a secret by name: connectors (secret:NAME) and gates (token secret). Agents get it by grants (`recipients`).
export function secretUsers(name: string, connectors: Connector[], gates: Gate[]): string[] {
  if (name === "CLAUDE_CODE_OAUTH_TOKEN") return ["every run"];
  return [
    ...connectors.filter((k) => connectorSecrets(k).includes(name)).map((k) => `connector ${k.name}`),
    ...gates.filter((g) => g.token_secret === name).map((g) => `gate ${g.name}`),
  ];
}

/// Secret names that connectors or gates refer to but nobody has set: they block something, so they are listed first.
export function missingSecrets(secrets: Secret[], connectors: Connector[], gates: Gate[]): string[] {
  const set = new Set(secrets.map((s) => s.name));
  const refs = [...connectors.flatMap(connectorSecrets), ...gates.map((g) => g.token_secret)];
  return [...new Set(refs)].filter((n) => !set.has(n));
}

/// A secret's possible or actual receiver.
export interface Recipient { scope: string; scope_id: string; label: string }

/// Everyone a secret can be given to: everyone, each department, each agent.
export const targets = (departments: Pick<Department, "id" | "name">[], agents: Pick<Agent, "id" | "name" | "owner_user_id">[]): Recipient[] => [
  { scope: "company", scope_id: "company", label: "everyone" },
  ...departments.map((d) => ({ scope: "department", scope_id: d.id, label: d.name })),
  ...agents.map((a) => ({ scope: "agent", scope_id: a.id, label: `@${a.name}${a.owner_user_id ? " (personal)" : ""}` })),
];

/// Who the secret `name` is given to, in the order of `all` (`targets`); a receiver not in it keeps its id.
export function recipients(grants: Grant[], name: string, all: Recipient[]): Recipient[] {
  const same = (a: { scope: string; scope_id: string }, b: { scope: string; scope_id: string }) => a.scope === b.scope && a.scope_id === b.scope_id;
  const given = grants.filter((g) => g.kind === "secret" && g.name === name && g.scope !== "project");
  return [
    ...all.filter((t) => given.some((g) => same(g, t))),
    ...given.filter((g) => !all.some((t) => same(g, t))).map((g) => ({ scope: g.scope, scope_id: g.scope_id, label: `${g.scope} ${g.scope_id}` })),
  ];
}

/// Who loses a secret that is deleted; `to` is null when the grants did not load.
export function lossText(to: string[] | null, users: string[]): string {
  const given = to === null ? "Who it is given to is unknown" : to.length ? `Given to ${to.join(", ")}` : "Given to nobody";
  const used = users.length ? `used by ${users.join(", ")}` : "not used by a connector or gate";
  const lose = to === null || to.length > 0 || users.length > 0;
  return `${given}; ${used}.${lose ? " They lose it with their next run." : ""}`;
}

/// A secret an agent can reach, with every condition under which it does.
export interface Access { name: string; direct: boolean; conditions: string[] }

/// The secrets the grants hand to this agent. A personal agent gets only its direct ones.
export function accessList(grants: Grant[], agent: Pick<Agent, "id" | "department_id" | "owner_user_id">, departments: Pick<Department, "id" | "name">[]): Access[] {
  const shared = !agent.owner_user_id;
  const dept = departments.find((d) => d.id === agent.department_id)?.name ?? agent.department_id;
  const ways: [string, string, string, boolean][] = [
    ["agent", agent.id, "direct · tasks and chats", true],
    ["company", "company", "everyone · tasks and chats", shared],
    ["department", agent.department_id, `department ${dept} · only tasks of ${dept}`, shared],
  ];
  const out = new Map<string, Access>();
  for (const [scope, id, text, applies] of ways) {
    if (!applies) continue;
    for (const name of grantsOf(grants, scope, id, "secret")) {
      const a = out.get(name) ?? { name, direct: false, conditions: [] };
      a.direct ||= scope === "agent";
      a.conditions.push(text);
      out.set(name, a);
    }
  }
  return [...out.values()].sort((a, b) => a.name.localeCompare(b.name));
}

/// The audit kind of an action: "member.remove" → "member".
export const auditKind = (action: string) => action.split(".")[0];

/// Audit entries matching who (everyone, people, agents), kind and words in action, target or detail.
export function filterAudit(list: AuditEntry[], who: string, kind: string, q: string, names: Map<string, string>): AuditEntry[] {
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  return list.filter((e) => {
    if (who === "people" && e.actor_kind !== "human") return false;
    if (who === "agents" && e.actor_kind !== "agent") return false;
    if (kind && auditKind(e.action) !== kind) return false;
    const hay = `${names.get(e.actor_id) ?? e.actor_id} ${e.action} ${e.target} ${JSON.stringify(e.detail)}`.toLowerCase();
    return words.every((w) => hay.includes(w));
  });
}

/// The next index for j/k in a list of `n` rows, clamped at the ends.
export const step = (n: number, at: number, dir: number) => (n ? Math.max(0, Math.min(n - 1, at + dir)) : 0);

// ---- Claude credentials for runs ----------------------------------------------------------------

export interface Cred { id: string; department_id: string | null; kind: "api_key" | "subscription"; label: string; position: number }
export interface CredBlock { state: "exhausted" | "refused" | "rate_limited"; since_ms: number; until_ms: number | null }
export interface CredStatus extends Cred { updated_ms: number | null; block: CredBlock | null }
export interface CredActive { credential: Cred | null; skipped: CredStatus[] }
export interface Credentials {
  company: CredStatus[];
  active: CredActive;
  departments: { id: string; name: string; list: CredStatus[]; active: CredActive }[];
}

/// Claude credentials are the worker's to hand out (one per run), never granted.
export const isCredential = (name: string) =>
  name.startsWith("claude:") || ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY_FALLBACK"].includes(name) || name.startsWith("ANTHROPIC_API_KEY:");

/// Whether a secret may be granted at all. Mirrors the server's `worker_only`, so the UI does not offer
/// what it would refuse.
export const grantable = (name: string, gates: Gate[]) =>
  !isCredential(name) && !/^(HOST_KEY_|RUNNER_PASSWORD_)/.test(name)
  && !["MAIL_SMTP_URL", "MAIL_FROM", "NEXTCLOUD_MIRROR_PASSWORD"].includes(name)
  && !gates.some((g) => g.token_secret === name);

/// Why a credential is skipped, in words: "credit used up since 14:02".
export function blockText(b: CredBlock | null, at: (ms: number) => string): string {
  if (!b) return "";
  if (b.state === "exhausted") return `credit used up since ${at(b.since_ms)}`;
  if (b.state === "refused") return `refused (auth failure) since ${at(b.since_ms)}${b.until_ms ? `, tried again at ${at(b.until_ms)}` : ""}`;
  return `rate-limited until ${at(b.until_ms ?? 0)}`;
}

/// The active line: which credential runs use, since when, and why the ones before it are skipped.
export function activeText(a: CredActive, at: (ms: number) => string): string {
  const why = a.skipped.map((s) => `${s.label}: ${blockText(s.block, at)}`).join("; ");
  if (!a.credential) return `No credential is free: runs wait (${why}).`;
  if (!why) return `Runs use ${a.credential.label}.`;
  const since = Math.max(...a.skipped.map((s) => s.block?.since_ms ?? 0));
  return `Runs use ${a.credential.label} since ${at(since)}: ${why}.`;
}

/// `xs` with the item at `from` moved to `to` (both clamped).
export function reorder<T>(xs: T[], from: number, to: number): T[] {
  const out = xs.slice();
  const t = Math.max(0, Math.min(out.length - 1, to));
  const [x] = out.splice(from, 1);
  if (x === undefined) return xs;
  out.splice(t, 0, x);
  return out;
}

/// The row under a pointer at `y`, from the rows' top/bottom edges; the last row below them all.
export function rowAt(edges: { top: number; bottom: number }[], y: number): number {
  const i = edges.findIndex((e) => y < (e.top + e.bottom) / 2);
  return i < 0 ? edges.length - 1 : i;
}

/// A field of a connector preset; `secret` values are stored as company secrets, never in the connector.
export interface PresetField { key: string; label: string; hint?: string; placeholder?: string; value?: string; secret?: boolean; optional?: boolean }
export interface Preset {
  id: string;
  label: string;
  hint: string;
  name: string;
  fields: PresetField[];
  /// The connector and the secrets to store for it; an empty optional field leaves its part out.
  build: (name: string, v: Record<string, string>) => { connector: Connector; secrets: Record<string, string> };
}

const words = (s: string) => s.split(/\s+/).filter(Boolean);
/// `Authorization: Bearer <token>` from the secret `<name>:token`; nothing without a token.
const bearer = (name: string, token: string): { headers: Record<string, string>; secrets: Record<string, string> } => token.trim()
  ? { headers: { Authorization: `secret:${name}:token` }, secrets: { [`${name}:token`]: `Bearer ${token.trim()}` } }
  : { headers: {}, secrets: {} };

/// The server's default toolsets (context, repos, issues, pull_requests, users) plus Actions; `repos` holds
/// delete_repository, so it is excluded by name. Merging stays with the GITHUB_TOKEN lock.
const GITHUB_TOOLS = { "X-MCP-Toolsets": "default,actions", "X-MCP-Exclude-Tools": "delete_repository" };

/// The ready-made kinds of connector for the New connector form; JSON stays available for everything else.
export const PRESETS: Preset[] = [
  {
    // The company's GITHUB_TOKEN pair, so the merge lock applies: agents without may_merge get the merge-less twin.
    id: "github", label: "GitHub", name: "github",
    hint: "GitHub's hosted MCP server: code, issues, pull requests and Actions, without delete_repository. Nothing to install. Uses the secrets GITHUB_TOKEN and GITHUB_TOKEN_NO_MERGE.",
    fields: [
      { key: "nomerge", label: "Token without merge rights", secret: true, optional: true, placeholder: "github_pat_…", hint: "Saved as GITHUB_TOKEN_NO_MERGE. Every agent that may not merge gets this one, so it must not be able to merge. Empty keeps the saved one." },
      { key: "merge", label: "Token that may merge", secret: true, optional: true, placeholder: "github_pat_…", hint: "Saved as GITHUB_TOKEN. Only agents with may_merge get it. github.com → Settings → Developer settings → Personal access tokens. Empty keeps the saved one." },
    ],
    build: (name, v) => ({
      connector: { name, kind: "http", url: "https://api.githubcopilot.com/mcp/", headers: { Authorization: "Bearer secret:GITHUB_TOKEN", ...GITHUB_TOOLS } },
      secrets: Object.fromEntries([["GITHUB_TOKEN_NO_MERGE", v.nomerge.trim()], ["GITHUB_TOKEN", v.merge.trim()]].filter(([, t]) => t)),
    }),
  },
  {
    id: "nextcloud", label: "Nextcloud", name: "nextcloud",
    hint: "Files, notes, calendar and contacts of one Nextcloud user (nextcloud-mcp-server). Needs uv on the server.",
    fields: [
      { key: "host", label: "Nextcloud URL", placeholder: "https://cloud.example.org" },
      { key: "user", label: "User" },
      { key: "password", label: "App password", secret: true, hint: "Nextcloud → Settings → Security → Devices & sessions → Create new app password." },
      { key: "command", label: "Path of uvx on the server", value: "/usr/local/bin/uvx", hint: "An absolute path; `which uvx` on the server shows it." },
    ],
    build: (name, v) => ({
      connector: {
        name, kind: "stdio", command: v.command.trim(), args: ["nextcloud-mcp-server", "run", "--transport", "stdio"],
        env: { NEXTCLOUD_HOST: v.host.trim(), NEXTCLOUD_USERNAME: v.user.trim(), NEXTCLOUD_PASSWORD: `secret:${name}:password` },
      },
      secrets: { [`${name}:password`]: v.password },
    }),
  },
  {
    id: "http", label: "Other server (URL)", name: "",
    hint: "Any MCP server reachable over HTTP(S).",
    fields: [
      { key: "url", label: "URL", placeholder: "https://mcp.example.org/mcp" },
      { key: "token", label: "Token", secret: true, optional: true, hint: "Sent as Authorization: Bearer <token>. Leave empty if the server needs none." },
    ],
    build: (name, v) => {
      const b = bearer(name, v.token);
      return { connector: { name, kind: "http", url: v.url.trim(), headers: b.headers }, secrets: b.secrets };
    },
  },
  {
    id: "stdio", label: "Program on the server", name: "",
    hint: "An MCP server installed on this machine, started for each run.",
    fields: [
      { key: "command", label: "Program", placeholder: "/usr/local/bin/my-mcp-server", hint: "An absolute path." },
      { key: "args", label: "Arguments", optional: true, placeholder: "stdio", hint: "Separated by spaces." },
      { key: "var", label: "Token variable", optional: true, placeholder: "API_TOKEN", hint: "The environment variable the program reads its token from." },
      { key: "token", label: "Token", secret: true, optional: true },
    ],
    build: (name, v) => {
      const token = v.var.trim() && v.token;
      return {
        connector: { name, kind: "stdio", command: v.command.trim(), args: words(v.args), env: token ? { [v.var.trim()]: `secret:${name}:token` } : {} },
        secrets: token ? { [`${name}:token`]: token } : {},
      };
    },
  },
];

/// What a picker offers: no archived projects, except the one already set there (`keep`).
export const activeProjects = (list: Project[], keep?: string | null) => list.filter((p) => p.archived_ms == null || p.id === keep);
