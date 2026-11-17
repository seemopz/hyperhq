import { useEffect, useRef, useSyncExternalStore } from "react";

/// One registry drives the status line, the ? help and the keydown handler, so a key is shown only where it works.
/// key: one key, keys joined by "/" ("j/k", "[/]"), "enter", "esc", "space" or a digit range ("1-8").
/// pane: the key works only while focus is in the pane with this data-pane name. status: shown in the status line.
export interface Hotkey {
  key: string;
  text: string;
  run: (key: string, e: KeyboardEvent) => void;
  status?: boolean;
  pane?: string;
}

const NAMES: Record<string, string> = { enter: "Enter", esc: "Escape", space: " " };

/// The KeyboardEvent.key values a label stands for.
export function keyList(label: string): string[] {
  const m = /^(\d)-(\d)$/.exec(label);
  if (m) return Array.from({ length: +m[2] - +m[1] + 1 }, (_, i) => String(+m[1] + i));
  if (label.length === 1) return [label];
  return label.split("/").map((k) => NAMES[k] ?? k);
}

/// The first entry for `key` in the first list that has one; pane keys only match inside their pane.
export function findKey(lists: Hotkey[][], key: string, pane: string | undefined): Hotkey | undefined {
  for (const list of lists) {
    const hit = list.find((h) => (!h.pane || h.pane === pane) && keyList(h.key).includes(key));
    if (hit) return hit;
  }
  return undefined;
}

type Scope = "page" | "global";
const layers: Record<Scope, Map<number, { keys: Hotkey[] }>> = { page: new Map(), global: new Map() };
let snap: { page: Hotkey[]; global: Hotkey[] } = { page: [], global: [] };
const subs = new Set<() => void>();
let nextId = 0;

function emit() {
  snap = { page: [...layers.page.values()].flatMap((l) => l.keys), global: [...layers.global.values()].flatMap((l) => l.keys) };
  subs.forEach((f) => f());
}
const subscribe = (f: () => void) => {
  subs.add(f);
  return () => subs.delete(f);
};

/// Registers keys while the component is mounted. Pages use "page"; the app frame uses "global" (page keys win).
export function useHotkeys(keys: Hotkey[], scope: Scope = "page") {
  const id = useRef(-1);
  if (id.current < 0) id.current = nextId++;
  const sig = keys.map((k) => `${k.key}\t${k.text}\t${k.status ?? ""}\t${k.pane ?? ""}`).join("\n");
  // The newest run functions without re-announcing: the status line only re-renders when a key or text changes.
  const entry = layers[scope].get(id.current);
  if (entry) entry.keys = keys;
  useEffect(() => {
    layers[scope].set(id.current, { keys });
    emit();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sig, scope]);
  useEffect(() => () => {
    layers[scope].delete(id.current);
    emit();
  }, [scope]);
}

/// The registered keys, for the status line and the help.
export const useHotkeyList = () => useSyncExternalStore(subscribe, () => snap, () => snap);

/// The one keydown handler; mounted once by the app frame.
export function useHotkeyHandler() {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey || e.defaultPrevented || e.isComposing) return;
      const el = e.target as HTMLElement;
      const tag = el.tagName?.toLowerCase();
      if (tag === "input" || tag === "textarea" || tag === "select" || el.isContentEditable) {
        if (e.key === "Escape") el.blur();
        return;
      }
      // Dialogs handle their own keys; Enter and Space on a focused control stay native.
      if (el.closest?.("dialog")) return;
      if ((e.key === "Enter" || e.key === " ") && el.closest?.("a[href], button, summary, label, [role=button], [role=tab], [role=radio]")) return;
      const pane = document.activeElement?.closest<HTMLElement>("[data-pane]")?.dataset.pane;
      // The live entries, not the snapshot: their run functions see the latest render (the snapshot only changes with the key texts).
      const live = (s: Scope) => [...layers[s].values()].flatMap((l) => l.keys);
      const k = findKey([live("page"), live("global")], e.key, pane);
      if (k) {
        e.preventDefault();
        k.run(e.key, e);
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);
}

const FOCUSABLE = "a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), summary, [tabindex='0']";

/// Focus the first visible control in a pane, or the pane itself.
export function focusIn(p: HTMLElement) {
  const el = [...p.querySelectorAll<HTMLElement>(FOCUSABLE)].find((x) => x.getClientRects().length);
  (el ?? p).focus();
}

/// [ and ]: the previous or next pane of the page.
export function movePane(dir: 1 | -1) {
  const panes = [...document.querySelectorAll<HTMLElement>("#app .pane")].filter((p) => !p.parentElement?.closest(".pane"));
  if (!panes.length) return;
  let at = panes.findIndex((p) => p.contains(document.activeElement));
  if (at < 0) at = dir > 0 ? -1 : 0;
  focusIn(panes[(at + dir + panes.length) % panes.length]);
}

const SYMBOLS: Record<string, string> = { enter: "↵", esc: "⎋", tab: "⇥", space: "␣", shift: "⇧", ctrl: "⌃" };

/// The label as the status line shows it: key names as symbols ("shift+enter" → "⇧↵").
export const keyText = (label: string) =>
  label === "[/]" ? "[ ]" : label.replace(/\b(enter|esc|tab|space|shift|ctrl)\b(\+)?/g, (_, name: string) => SYMBOLS[name]);
