import { useEffect, useState } from "react";

// Hash routes: #/c/<slug>/<view>[/<id>]; the company page has one route per section: #/c/<slug>/company/<section>.
export const COMPANY_SECTIONS = [
  ["mission", "Mission"],
  ["goals", "Goals"],
  ["projects", "Projects"],
  ["members", "Members"],
  ["settings", "Settings"],
  ["routines", "Routines"],
  ["templates", "Agent templates"],
  ["gates", "Approval gates"],
  ["deck", "Deck mirror"],
  ["audit", "Audit log"],
] as const;
export type CompanySection = (typeof COMPANY_SECTIONS)[number][0];
/// Sections members and viewers may read; the rest is for admins.
export const OPEN_SECTIONS: CompanySection[] = ["mission", "goals", "projects", "members"];
const isSection = (s: string | undefined): s is CompanySection => COMPANY_SECTIONS.some(([id]) => id === s);

export type Route =
  | { view: "home" }
  | { view: "me" }
  | { view: "system" }
  | { view: "inbox" | "board" | "agents" | "costs" | "docs" | "connectors" | "secrets"; slug: string }
  | { view: "company"; slug: string; section: CompanySection }
  | { view: "task" | "agent" | "chat" | "doc"; slug: string; id: string };

export function parse(hash: string): Route {
  const parts = hash.replace(/^#\/?/, "").split("/").filter(Boolean).map(decodeURIComponent);
  if (parts[0] === "me") return { view: "me" };
  if (parts[0] === "system") return { view: "system" };
  if (parts[0] !== "c" || !parts[1]) return { view: "home" };
  const slug = parts[1];
  switch (parts[2]) {
    case "tasks":
      return parts[3] ? { view: "task", slug, id: parts[3] } : { view: "board", slug };
    case "agents":
      return parts[3] ? { view: "agent", slug, id: parts[3] } : { view: "agents", slug };
    case "chats":
      return parts[3] ? { view: "chat", slug, id: parts[3] } : { view: "agents", slug };
    case "docs":
      return parts[3] ? { view: "doc", slug, id: parts[3] } : { view: "docs", slug };
    case "company":
      return { view: "company", slug, section: isSection(parts[3]) ? parts[3] : "mission" };
    case "board":
    case "costs":
    case "inbox":
    case "connectors":
    case "secrets":
      return { view: parts[2], slug };
    default:
      return { view: "inbox", slug };
  }
}

export function href(route: Route): string {
  if (route.view === "home") return "#/";
  if (route.view === "me") return "#/me";
  if (route.view === "system") return "#/system";
  const base = `#/c/${encodeURIComponent(route.slug)}`;
  switch (route.view) {
    case "task":
      return `${base}/tasks/${encodeURIComponent(route.id)}`;
    case "agent":
      return `${base}/agents/${encodeURIComponent(route.id)}`;
    case "chat":
      return `${base}/chats/${encodeURIComponent(route.id)}`;
    case "doc":
      return `${base}/docs/${encodeURIComponent(route.id)}`;
    case "company":
      return route.section === "mission" ? `${base}/company` : `${base}/company/${route.section}`;
    default:
      return `${base}/${route.view}`;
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
