import { describe as suite, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { ShellContext } from "./common";
import type { Goal, Project } from "../api";
import { accessList, grantable, lossText, recipients, targets, activeProjects, activeText, auditKind, isCredential, reorder, rowAt, type CredStatus, connectorSecrets, cronText, descendants, filterAudit, goalTree, grantsOf, missingSecrets, PRESETS, secretUsers, step, type AuditEntry } from "./company/model";
import { Goals, Projects } from "./company/Basics";
import { NewLogin, Rename, Members } from "./company/Members";
import { connectorTarget } from "./company/Connectors";
import { CredentialList } from "./company/Credentials";

// The modal portals into document.body, which a server render has not.
vi.mock("./common", async (orig) => ({ ...(await orig<typeof import("./common")>()), Modal: ({ children }: { children: unknown }) => children }));

const goal = (id: string, parent: string | null = null, status = "active"): Goal => ({ id, title: id, description: "", parent_goal_id: parent, status });

suite("company goals", () => {
  it("draws sub-goals under their parent and roots a goal whose parent is filtered out", () => {
    const goals = [goal("ship"), goal("tty", "ship"), goal("login", "ship"), goal("cost"), goal("old", "cost", "dropped"), goal("deep", "old")];
    expect(goalTree(goals, "active").map((r) => r.prefix + r.goal.id)).toEqual(["ship", "├─ tty", "└─ login", "cost", "deep"]);
    expect(goalTree(goals, "all").map((r) => r.prefix + r.goal.id)).toEqual(["ship", "├─ tty", "└─ login", "cost", "└─ old", "   └─ deep"]);
  });

  it("never loops on a cycle and never offers a goal's own descendants as its parent", () => {
    expect(goalTree([goal("a", "b"), goal("b", "a")], "all").map((r) => r.prefix + r.goal.id)).toEqual(["a", "└─ b"]);
    expect([...descendants([goal("a"), goal("b", "a"), goal("c", "b"), goal("d")], "a")].sort()).toEqual(["b", "c"]);
  });

  it("shows status chips, not controls, to people who are not admins", () => {
    const html = renderToStaticMarkup(createElement(Goals, { goals: [goal("ship"), goal("tty", "ship")], error: null, done: () => undefined }));
    expect(html).toContain("└─ ");
    expect(html).toContain('class="chip vio"');
    expect(html).not.toContain("<select");
    expect(html).toContain("you are member");
  });
});

const project = (id: string, archived_ms: number | null = null): Project => ({ id, name: `proj-${id}`, description: "", repo_url: null, repo_secret: null, folder: null, connectors: [], department_id: "general", archived_ms });

suite("archived projects", () => {
  it("are offered in no picker, except where one is already set", () => {
    const list = [project("a"), project("b", 1)];
    expect(activeProjects(list).map((p) => p.id)).toEqual(["a"]);
    expect(activeProjects(list, "b").map((p) => p.id)).toEqual(["a", "b"]);
  });

  it("stay out of the project list until asked for", () => {
    const html = renderToStaticMarkup(createElement(Projects, { projects: [project("a"), project("b", 1)], members: [], settings: null, error: null, done: () => undefined }));
    expect(html).toContain("proj-a");
    expect(html).not.toContain("proj-b");
    expect(html).toContain("Show archived (1)");
  });
});

suite("company routines", () => {
  it("reads simple cron patterns as words and leaves the rest alone", () => {
    expect(cronText("0 7 * * 1-5")).toBe("weekdays at 07:00");
    expect(cronText("30 18 * * *")).toBe("every day at 18:30");
    expect(cronText("5 9 * * 1,3")).toBe("Mondays, Wednesdays at 09:05");
    expect(cronText("0 6 1 * *")).toBe("monthly on day 1 at 06:00");
    expect(cronText("*/5 * * * *")).toBe("");
    expect(cronText("0 7 1 * 1")).toBe("");
    expect(cronText(null)).toBe("");
  });
});

suite("connectors and secrets", () => {
  const github = { name: "github", kind: "stdio", command: "/bin/gh", args: ["stdio"], env: { TOKEN: "secret:github:token", MODE: "ro" } };
  const docs = { name: "docs", kind: "http", url: "https://mcp.example.org", headers: { Authorization: "secret:docs" } };
  const gates = [{ name: "deploy", url: "https://gate", token_secret: "gate:deploy" }];

  it("finds the secrets a connector needs and who uses a secret", () => {
    expect(connectorSecrets(github)).toEqual(["github:token"]);
    expect(connectorSecrets({ name: "x", kind: "http" })).toEqual([]);
    expect(secretUsers("docs", [github, docs], gates)).toEqual(["connector docs"]);
    expect(secretUsers("gate:deploy", [github, docs], gates)).toEqual(["gate deploy"]);
    expect(secretUsers("CLAUDE_CODE_OAUTH_TOKEN", [], [])).toEqual(["every run"]);
  });

  it("picks the grants of one department or project by kind", () => {
    const g = (scope: string, scope_id: string, kind: string, name: string) => ({ scope, scope_id, kind, name });
    const all = [g("department", "ops", "secret", "a"), g("department", "ops", "connector", "gh"), g("department", "dev", "secret", "b"), g("project", "ops", "secret", "c")];
    expect(grantsOf(all, "department", "ops", "secret")).toEqual(["a"]);
    expect(grantsOf(all, "department", "ops", "connector")).toEqual(["gh"]);
    expect(grantsOf(all, "project", "ops", "secret")).toEqual(["c"]);
    expect(grantsOf(all, "project", "dev", "secret")).toEqual([]);
  });

  const given = (scope: string, scope_id: string, name: string) => ({ scope, scope_id, kind: "secret", name });
  const departments = [{ id: "ops", name: "Ops" }, { id: "dev", name: "Dev" }];
  const all = targets(departments, [{ id: "a1", name: "scout", owner_user_id: null }, { id: "a2", name: "mine", owner_user_id: "u" }]);

  it("labels who a secret is given to", () => {
    const grants = [given("agent", "a2", "T"), given("agent", "a1", "T"), given("company", "company", "T"), given("department", "ops", "T"),
      given("agent", "gone", "T"), given("project", "p", "T"), given("agent", "a1", "OTHER"), { scope: "department", scope_id: "dev", kind: "connector", name: "T" }];
    expect(recipients(grants, "T", all).map((r) => r.label)).toEqual(["everyone", "Ops", "@scout", "@mine (personal)", "agent gone"]);
  });

  it("lists what reaches an agent, with every condition", () => {
    const grants = [given("agent", "a1", "BOTH"), given("company", "company", "BOTH"), given("department", "ops", "DEPT"),
      given("department", "dev", "FOREIGN"), given("agent", "a2", "THEIRS"), given("project", "ops", "PROJECT"), { scope: "department", scope_id: "ops", kind: "connector", name: "gh" }];
    const scout = { id: "a1", department_id: "ops", owner_user_id: null };
    expect(accessList(grants, scout, departments)).toEqual([
      { name: "BOTH", direct: true, conditions: ["direct · tasks and chats", "everyone · tasks and chats"] },
      { name: "DEPT", direct: false, conditions: ["department Ops · only tasks of Ops"] },
    ]);
    // A personal agent gets neither the company's nor its department's secrets.
    expect(accessList(grants, { ...scout, owner_user_id: "u" }, departments)).toEqual([{ name: "BOTH", direct: true, conditions: ["direct · tasks and chats"] }]);
  });

  it("says who loses a deleted secret", () => {
    expect(lossText(["everyone", "@scout"], ["connector gh"])).toBe("Given to everyone, @scout; used by connector gh. They lose it with their next run.");
    expect(lossText([], [])).toBe("Given to nobody; not used by a connector or gate.");
    expect(lossText(null, [])).toBe("Who it is given to is unknown; not used by a connector or gate. They lose it with their next run.");
  });

  it("offers no grant of what HyperHQ keeps to itself", () => {
    const names = ["GITHUB_TOKEN", "HOST_KEY_MAC", "RUNNER_PASSWORD_MAC", "MAIL_FROM", "ANTHROPIC_API_KEY", "gate:deploy"];
    expect(names.filter((n) => grantable(n, gates))).toEqual(["GITHUB_TOKEN"]);
  });

  it("lists referenced secrets that nobody has set", () => {
    expect(missingSecrets([{ name: "docs", updated_ms: 0, updated_by: "" }], [github, docs, { ...github, name: "gh2" }], gates)).toEqual(["github:token", "gate:deploy"]);
  });

  it("shows a connector's command or URL", () => {
    expect(connectorTarget(github)).toBe("/bin/gh stdio");
    expect(connectorTarget(docs)).toBe("https://mcp.example.org");
    expect(connectorTarget({ name: "x", kind: "stdio" })).toBe("");
  });

  const preset = (id: string) => PRESETS.find((p) => p.id === id)!;
  it("builds connectors from presets, with tokens as secrets", () => {
    const gh = preset("github").build("gh", { nomerge: " pat1 ", merge: "" });
    expect(gh).toEqual({
      connector: { name: "gh", kind: "http", url: "https://api.githubcopilot.com/mcp/", headers: { Authorization: "Bearer secret:GITHUB_TOKEN", "X-MCP-Toolsets": "default,actions", "X-MCP-Exclude-Tools": "delete_repository" } },
      secrets: { GITHUB_TOKEN_NO_MERGE: "pat1" },
    });
    expect(connectorSecrets(gh.connector)).toEqual(["GITHUB_TOKEN", "GITHUB_TOKEN_NO_MERGE"]);
    const nc = preset("nextcloud").build("nc", { host: "https://c.org", user: "bot", password: "pw", command: "/bin/uvx" });
    expect(nc.connector.env).toEqual({ NEXTCLOUD_HOST: "https://c.org", NEXTCLOUD_USERNAME: "bot", NEXTCLOUD_PASSWORD: "secret:nc:password" });
    expect(connectorSecrets(nc.connector)).toEqual(Object.keys(nc.secrets));
  });
  it("leaves out optional tokens", () => {
    expect(preset("http").build("x", { url: "https://m.org", token: "" })).toEqual({ connector: { name: "x", kind: "http", url: "https://m.org", headers: {} }, secrets: {} });
    expect(preset("stdio").build("p", { command: "/bin/p", args: " a  b ", var: "", token: "t" })).toEqual({ connector: { name: "p", kind: "stdio", command: "/bin/p", args: ["a", "b"], env: {} }, secrets: {} });
    expect(preset("stdio").build("p", { command: "/bin/p", args: "", var: "KEY", token: "t" }).secrets).toEqual({ "p:token": "t" });
  });
});

suite("audit log", () => {
  const e = (seq: number, actor_kind: string, action: string, target = ""): AuditEntry => ({ seq, ts_ms: 0, actor_kind, actor_id: `id${seq}`, action, target, detail: { seq } });
  const list = [e(1, "human", "member.remove", "u1"), e(2, "agent", "task.update", "t1"), e(3, "human", "secret.write", "github:token")];

  it("filters by who, kind and words, with names for ids", () => {
    const names = new Map([["id1", "Mira Koch"]]);
    expect(auditKind("service_key.create")).toBe("service_key");
    expect(filterAudit(list, "agents", "", "", names).map((x) => x.seq)).toEqual([2]);
    expect(filterAudit(list, "everyone", "secret", "", names).map((x) => x.seq)).toEqual([3]);
    expect(filterAudit(list, "people", "", "mira remove", names).map((x) => x.seq)).toEqual([1]);
    expect(filterAudit(list, "everyone", "", "nothing like this", names)).toEqual([]);
  });

  it("clamps the j/k cursor at both ends", () => {
    expect(step(3, 2, 1)).toBe(2);
    expect(step(3, 0, -1)).toBe(0);
    expect(step(0, 0, 1)).toBe(0);
  });
});

suite("new login", () => {
  it("asks for the username before the e-mail", () => {
    const html = renderToStaticMarkup(createElement(NewLogin, { close: () => undefined, done: () => undefined }));
    expect(html).toContain("Username");
    expect(html.indexOf("Username")).toBeLessThan(html.indexOf("E-mail"));
  });
});

suite("rename", () => {
  const user = (id: string, directory: boolean, directory_missing = false) => ({ id, username: `u-${id}`, email: "", name: id, instance_admin: false, disabled: false, directory, directory_missing });
  const member = (id: string) => ({ user_id: id, name: id, role: "member", reports_to: null });
  const render = (el: ReturnType<typeof createElement>) =>
    renderToStaticMarkup(createElement(ShellContext.Provider, { value: { newTask: () => undefined, role: "admin", own: [], leads: [], refreshUser: () => undefined, agents: [], refreshAgents: () => undefined } }, el));

  it("offers Rename for local accounts, including the admin themself, but not for directory people", () => {
    const html = render(createElement(Members, {
      members: [member("me"), member("loc"), member("dir")] as never, users: [user("me", false), user("loc", false), user("dir", true)],
      me: "me", error: null, done: () => undefined,
    }));
    expect(html.match(/>Rename</g)).toHaveLength(2);
    expect(html.match(/>Reset password</g)).toHaveLength(1);
  });

  it("marks a directory account that is missing from the directory, and only that one", () => {
    const html = render(createElement(Members, {
      members: [member("me"), member("dir"), member("gone")] as never, users: [user("me", false), user("dir", true), user("gone", true, true)],
      me: "me", error: null, done: () => undefined,
    }));
    expect(html.match(/missing from the directory/g)).toHaveLength(1);
    expect(html.indexOf("missing from the directory")).toBeGreaterThan(html.indexOf("gone"));
  });

  it("starts the modal with the current username and limits it to 32 characters", () => {
    const html = render(createElement(Rename, { member: member("loc") as never, self: false, refreshUser: () => undefined, username: "alice", close: () => undefined, done: () => undefined }));
    expect(html).toContain('value="alice"');
    expect(html).toContain('maxLength="32"');
  });
});

suite("claude access", () => {
  const at = (ms: number) => `t${ms}`;
  const st = (id: string, label: string, block: CredStatus["block"] = null): CredStatus =>
    ({ id, label, kind: "api_key", department_id: null, position: 0, updated_ms: 1, block });
  it("says which credential runs use, since when and why", () => {
    expect(activeText({ credential: st("a", "API key 1"), skipped: [] }, at)).toBe("Runs use API key 1.");
    expect(activeText({ credential: st("s", "Subscription"), skipped: [st("a", "API key 1", { state: "exhausted", since_ms: 5, until_ms: null })] }, at))
      .toBe("Runs use Subscription since t5: API key 1: credit used up since t5.");
    expect(activeText({ credential: null, skipped: [st("s", "Subscription", { state: "rate_limited", since_ms: 3, until_ms: 9 })] }, at))
      .toBe("No credential is free: runs wait (Subscription: rate-limited until t9).");
    expect(activeText({ credential: st("s", "Subscription"), skipped: [st("a", "API key 1", { state: "refused", since_ms: 4, until_ms: null })] }, at))
      .toBe("Runs use Subscription since t4: API key 1: refused (auth failure) since t4.");
    expect(activeText({ credential: st("s", "Subscription"), skipped: [st("a", "API key 1", { state: "refused", since_ms: 4, until_ms: 8 })] }, at))
      .toBe("Runs use Subscription since t4: API key 1: refused (auth failure) since t4, tried again at t8.");
  });
  it("moves a credential to any place, and finds the drop row under the pointer", () => {
    expect(reorder(["k1", "sub", "k2", "k3", "k4"], 3, 0)).toEqual(["k3", "k1", "sub", "k2", "k4"]);
    expect(reorder(["k1", "sub", "k2"], 0, 9)).toEqual(["sub", "k2", "k1"]);
    const edges = [{ top: 0, bottom: 40 }, { top: 40, bottom: 80 }, { top: 80, bottom: 120 }];
    expect([rowAt(edges, 5), rowAt(edges, 61), rowAt(edges, 500)]).toEqual([0, 2, 2]);
  });
  it("draws each credential with its place, move buttons and Use again when used up", () => {
    const list = [st("a", "API key 1", { state: "exhausted", since_ms: 1, until_ms: null }), st("b", "API key 2")];
    const html = renderToStaticMarkup(createElement(CredentialList, { list, dept: null, reload: () => undefined }));
    expect(html).toContain("1.</span> API key 1");
    expect(html).toContain('aria-label="Move API key 2 up"');
    expect(html).toContain('aria-label="Drag API key 1"');
    expect(html).toContain("credit used up since");
    expect(html.match(/Use again/g)?.length).toBe(1);
  });
  it("keeps credentials out of the grant list", () => {
    expect(["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "claude:0193", "ANTHROPIC_API_KEY:ops", "github:token"].filter((n) => !isCredential(n))).toEqual(["github:token"]);
  });
});
