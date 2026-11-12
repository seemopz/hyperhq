import { useEffect, useState } from "react";

// Hash routes for the one company of this instance: #/<view>[/<id>]. Admin pages live under #/admin/<section>.
export const ADMIN_SECTIONS = [
  ["settings", "Settings"],
  ["claude", "Claude access"],
  ["secrets", "Secrets"],
  ["connectors", "Connectors"],
  ["templates", "Agent templates"],
  ["gates", "Approval gates"],
  ["deck", "Nextcloud mirror"],
  ["audit", "Audit log"],
  ["system", "System"],
] as const;
export type AdminSection = (typeof ADMIN_SECTIONS)[number][0];
const isSection = (s: string | undefined): s is AdminSection => ADMIN_SECTIONS.some(([id]) => id === s);

export type Route =
  | { view: "me" | "inbox" | "board" | "docs" | "notes" | "projects" | "departments" | "agents" | "people" | "mission" | "costs" }
  | { view: "task" | "department" | "agent" | "chat" | "doc" | "note"; id: string }
  | { view: "admin"; section: AdminSection };

export function parse(hash: string): Route {
  const [a, b, c] = hash.replace(/^#\/?/, "").split("/").filter(Boolean).map(decodeURIComponent);
  switch (a) {
    case "me":
    case "board":
    case "projects":
      return { view: a };
    case "tasks":
      return b ? { view: "task", id: b } : { view: "board" };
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
      return { view: "admin", section: isSection(b) ? b : "settings" };
    default:
      return { view: "inbox" };
  }
}

export function href(route: Route): string {
  const id = "id" in route ? encodeURIComponent(route.id) : "";
  switch (route.view) {
    case "task":
      return `#/tasks/${id}`;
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
