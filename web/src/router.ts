import { useEffect, useState } from "react";

// Hash routes: #/c/<slug>/<view>[/<id>]
export type Route =
  | { view: "home" }
  | { view: "me" }
  | { view: "inbox" | "board" | "agents" | "company" | "costs" | "docs" | "connectors" | "secrets"; slug: string }
  | { view: "task" | "agent" | "chat" | "doc"; slug: string; id: string };

export function parse(hash: string): Route {
  const parts = hash.replace(/^#\/?/, "").split("/").filter(Boolean).map(decodeURIComponent);
  if (parts[0] === "me") return { view: "me" };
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
    case "board":
    case "company":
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
