import { useEffect, useState } from "react";

// Hash routes for the one company of this instance: #/<view>[/<id>]. Admin pages live under #/admin/<section>.
export const ADMIN_SECTIONS = [
  ["settings", "Settings"],
  ["claude", "Claude access"],
  ["connectors", "Connectors"],
  ["hosts", "Remote hosts"],
  ["secrets", "Secrets & keys"],
  ["gates", "Approval gates"],
  ["deck", "Nextcloud mirror"],
  ["system", "Instance"],
  ["audit", "Audit log"],
] as const;
export type AdminSection = (typeof ADMIN_SECTIONS)[number][0];
const isSection = (s: string | undefined): s is AdminSection => ADMIN_SECTIONS.some(([id]) => id === s);

/// The admin nav: one item per group, the group's sections as tabs on its page. "system" (Instance) is for the Owner only.
export const ADMIN_GROUPS: [string, AdminSection[]][] = [
  ["Settings", ["settings"]],
  ["Claude access", ["claude"]],
  ["Integrations", ["connectors", "hosts", "secrets", "gates", "deck"]],
  ["System", ["system", "audit"]],
];

/// The sections of a group one may open: Instance only for the Owner.
export const groupSections = (sections: AdminSection[], owner: boolean) => sections.filter((s) => s !== "system" || owner);

/// The group a section belongs to.
export const adminGroup = (section: AdminSection) => ADMIN_GROUPS.find(([, list]) => list.includes(section))!;

export type Route =
  | { view: "me" | "dashboard" | "inbox" | "board" | "docs" | "notes" | "projects" | "departments" | "agents" | "people" | "mission" | "costs" }
  | { view: "task"; id: string; run?: string }
  | { view: "department" | "agent" | "chat" | "doc" | "note"; id: string }
  | { view: "admin"; section: AdminSection };

export function parse(hash: string): Route {
  const [a, b, c, d] = hash.replace(/^#\/?/, "").split("/").filter(Boolean).map(decodeURIComponent);
  switch (a) {
    case "me":
    case "dashboard":
    case "board":
    case "projects":
      return { view: a };
    case "tasks":
      // `#/tasks/<id>/runs/<run>` opens that run's protocol.
      return b ? { view: "task", id: b, ...(c === "runs" && d ? { run: d } : {}) } : { view: "board" };
    case "docs":
      return b ? { view: "doc", id: b } : { view: "docs" };
    case "notes":
      return b ? { view: "note", id: b } : { view: "notes" };
    case "team":
      if (b === "people") return { view: "people" };
      if (b === "departments") return c ? { view: "department", id: c } : { view: "departments" };
      if (b === "agents") return c ? { view: "agent", id: c } : { view: "agents" };
      if (b === "chats" && c) return { view: "chat", id: c };
      return { view: "agents" };
    case "company":
      return { view: b === "costs" ? "costs" : "mission" };
    case "admin":
      // Agent templates moved to the Agents page.
      if (b === "templates") return { view: "agents" };
      return { view: "admin", section: isSection(b) ? b : "settings" };
    default:
      return { view: "inbox" };
  }
}

export function href(route: Route): string {
  const id = "id" in route ? encodeURIComponent(route.id) : "";
  switch (route.view) {
    case "task":
      return `#/tasks/${id}${route.run ? `/runs/${encodeURIComponent(route.run)}` : ""}`;
    case "doc":
      return `#/docs/${id}`;
    case "note":
      return `#/notes/${id}`;
    case "agent":
      return `#/team/agents/${id}`;
    case "chat":
      return `#/team/chats/${id}`;
    case "department":
      return `#/team/departments/${id}`;
    case "departments":
    case "agents":
      return `#/team/${route.view}`;
    case "people":
      return "#/team/people";
    case "mission":
    case "costs":
      return `#/company/${route.view}`;
    case "admin":
      return `#/admin/${route.section}`;
    default:
      return `#/${route.view}`;
  }
}

export function useRoute(): Route {
  const [route, setRoute] = useState(() => parse(location.hash));
  useEffect(() => {
    const on = () => setRoute(parse(location.hash));
    addEventListener("hashchange", on);
    return () => removeEventListener("hashchange", on);
  }, []);
  return route;
}
