import { describe as suite, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { ShellContext } from "./common";
import type { Goal } from "../api";
import { activeText, auditKind, isCredential, connectorSecrets, cronText, descendants, filterAudit, goalTree, grantsOf, missingSecrets, secretUsers, step, type AuditEntry } from "./company/model";
import { Goals } from "./company/Basics";
import { NewLogin, Rename, Members } from "./company/Members";
import { connectorTarget } from "./company/Connectors";
import { CredentialLine } from "./company/Credentials";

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

  it("lists referenced secrets that nobody has set", () => {
    expect(missingSecrets([{ name: "docs", updated_ms: 0, updated_by: "" }], [github, docs, { ...github, name: "gh2" }], gates)).toEqual(["github:token", "gate:deploy"]);
  });

  it("shows a connector's command or URL", () => {
    expect(connectorTarget(github)).toBe("/bin/gh stdio");
    expect(connectorTarget(docs)).toBe("https://mcp.example.org");
    expect(connectorTarget({ name: "x", kind: "stdio" })).toBe("");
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
    renderToStaticMarkup(createElement(ShellContext.Provider, { value: { newTask: () => undefined, role: "admin", own: [], leads: [], refreshUser: () => undefined } }, el));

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
  const st = (name: string, block: { state: "exhausted" | "rate_limited"; since_ms: number; until_ms: number | null } | null) => ({ name, stored: true, updated_ms: 1, block });
  it("says which credential runs use, since when and why", () => {
    expect(activeText({ name: "ANTHROPIC_API_KEY", skipped: [] }, at)).toBe("Runs use the API key.");
    expect(activeText({ name: "CLAUDE_CODE_OAUTH_TOKEN", skipped: [st("ANTHROPIC_API_KEY", { state: "exhausted", since_ms: 5, until_ms: null })] }, at))
      .toBe("Runs use the subscription since t5: the API key: credit used up since t5.");
    expect(activeText({ name: null, skipped: [st("CLAUDE_CODE_OAUTH_TOKEN", { state: "rate_limited", since_ms: 3, until_ms: 9 })] }, at))
      .toBe("No credential is free: runs wait (the subscription: rate-limited until t9).");
  });
});

suite("claude access lines", () => {
  const line = (status: Parameters<typeof CredentialLine>[0]["status"]) =>
    renderToStaticMarkup(createElement(CredentialLine, { title: "API key", hint: "h", status, busy: false, set: () => undefined, remove: () => undefined, reset: () => undefined }));
  it("offers Set when missing, Replace and Remove when set, Use again when used up", () => {
    const missing = line({ name: "ANTHROPIC_API_KEY", stored: false, updated_ms: null, block: null });
    expect(missing).toContain("not set");
    expect(missing).toContain(">Set<");
    expect(missing).not.toContain("Remove");
    const set = line({ name: "ANTHROPIC_API_KEY", stored: true, updated_ms: 1, block: null });
    expect(set).toContain("Replace");
    expect(set).toContain("Remove");
    expect(set).not.toContain("Use again");
    const used = line({ name: "ANTHROPIC_API_KEY", stored: true, updated_ms: 1, block: { state: "exhausted", since_ms: 1, until_ms: null } });
    expect(used).toContain("credit used up since");
    expect(used).toContain("Use again");
  });
  it("keeps credentials out of the grant list", () => {
    expect(["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY:ops", "github:token"].filter((n) => !isCredential(n))).toEqual(["github:token"]);
  });
});
