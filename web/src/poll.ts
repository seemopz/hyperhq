import { useCallback, useEffect, useRef, useState } from "react";

/// The last data of each poll, so a view opened again shows it at once while it reloads. Keyed by
/// the poll's code and its `deps`, which must name everything the fetch depends on (as they already
/// must for the poll to reload when it changes). Belongs to one signed-in user: `pollsFor`.
const cache = new Map<string, unknown>();
const CACHE_ENTRIES = 50;
let owner: string | null = null;

/// Drops every cached poll when the signed-in user changes (or nobody is signed in), so nobody sees
/// another person's data. Cheap to call on every render.
export function pollsFor(user: string | null) {
  if (user === owner) return;
  cache.clear();
  owner = user;
}

/// `""` (nothing cached) for deps JSON cannot write, such as a cycle.
export function pollKey(fn: () => unknown, deps: unknown[]): string {
  try {
    return `${fn.toString()}\u0000${JSON.stringify(deps)}`;
  } catch {
    return "";
  }
}

export function cached<T>(key: string): T | null {
  return key && cache.has(key) ? (cache.get(key) as T) : null;
}

/// `user`: whose request it was; an answer that arrives after a change of user is dropped.
export function remember(key: string, data: unknown, user: string | null = owner) {
  if (!key || user !== owner) return;
  // Oldest first: a Map keeps insertion order, so a re-set entry moves to the end.
  cache.delete(key);
  cache.set(key, data);
  while (cache.size > CACHE_ENTRIES) cache.delete(cache.keys().next().value as string);
}

/// Loads `fn` now and every `ms` while the tab is visible. `reload()` loads at once. New `deps` start
/// from what this poll last loaded for them, or no data; a new `ms` only changes the pace.
export function usePoll<T>(fn: () => Promise<T>, ms: number, deps: unknown[]) {
  const key = pollKey(fn, deps);
  const [data, setData] = useState<T | null>(() => cached<T>(key));
  const [error, setError] = useState<string | null>(null);
  const fnRef = useRef(fn);
  fnRef.current = fn;
  const keyRef = useRef(key);
  keyRef.current = key;
  // Only the newest request may set state: a slow answer for the previous view (or an older poll)
  // must not overwrite a newer one.
  const seq = useRef(0);
  const reload = useCallback(async () => {
    const mine = ++seq.current;
    const [k, user] = [keyRef.current, owner];
    try {
      const d = await fnRef.current();
      remember(k, d, user);
      if (mine !== seq.current) return;
      setData(d);
      setError(null);
    } catch (e) {
      if (mine !== seq.current) return;
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);
  useEffect(() => {
    setData(cached<T>(keyRef.current));
    reload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  useEffect(() => {
    if (!ms) return;
    const t = setInterval(() => {
      if (!document.hidden) reload();
    }, ms);
    return () => clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ms, ...deps]);
  return { data, error, reload };
}
