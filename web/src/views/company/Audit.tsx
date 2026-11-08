import { useEffect, useRef, useState } from "react";
import { co, type Project } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { Button, Empty, ErrorLine, useAction, useDraft, when } from "../common";
import { auditKind, filterAudit, type AuditEntry, type Member } from "./model";
import { NotAllowed, SectionPane } from "./parts";

const PAGE = 200;

/// The append-only audit log (spec §14), newest first, 200 at a time; filtered by who, kind and words. Company admins.
export function AuditLog({ slug, members, projects }: { slug: string; members: Member[]; projects: Project[] }) {
  const [entries, setEntries] = useState<AuditEntry[] | null>(null);
  const [more, setMore] = useState(true);
  const [who, setWho] = useState("everyone");
  const [kind, setKind] = useState("");
  const [q, setQ] = useDraft(`audit-q:${slug}`);
  const act = useAction();
  const search = useRef<HTMLInputElement>(null);
  // Targets and actors as names where the page knows them (people, projects); other ids stay as they are.
  const names = new Map([...members.map((m) => [m.user_id, m.name] as const), ...projects.map((p) => [p.id, p.name] as const)]);
  const load = (from: AuditEntry[]) => {
    const before = from.length ? from[from.length - 1].seq : Number.MAX_SAFE_INTEGER;
    return act.run(async () => {
      const page = (await co(slug)("GET", `/audit?before=${before}`)) as AuditEntry[];
      setEntries([...from, ...page]);
      setMore(page.length === PAGE);
    });
  };
  useEffect(() => {
    load([]);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [slug]);
  const allowed = act.error !== "not allowed";
  useHotkeys(allowed ? [{ key: "/", text: "search", status: true, run: () => search.current?.focus() }] : []);
  if (!allowed) return <SectionPane slug={slug} title="audit log"><NotAllowed what="the audit log" /></SectionPane>;
  const kinds = [...new Set((entries ?? []).map((e) => auditKind(e.action)))].sort();
  const shown = filterAudit(entries ?? [], who, kind, q, names);
  const actor = (e: AuditEntry) => names.get(e.actor_id) ?? `${e.actor_kind === "human" ? "person" : e.actor_kind} …${e.actor_id.slice(-6)}`;
  return (
    <SectionPane slug={slug} title={`audit log${entries ? ` ${entries.length}${more ? "+" : ""}` : ""}`} className="flush">
      <div className="tools">
        <select aria-label="Who" value={who} onChange={(e) => setWho(e.target.value)}>
          {["everyone", "people", "agents"].map((w) => <option key={w}>{w}</option>)}
        </select>
        <select aria-label="Kind" value={kind} onChange={(e) => setKind(e.target.value)}>
          <option value="">all kinds</option>
          {kinds.map((k) => <option key={k} value={k}>{k.replace(/_/g, " ")}</option>)}
        </select>
        <input ref={search} type="search" className="co-search" value={q} onChange={(e) => setQ(e.target.value)} placeholder="search"
          aria-label="Search the loaded audit entries" autoComplete="off" spellCheck={false} onKeyDown={(e) => { if (e.key === "Escape" && q) setQ(""); }} />
        <span className="fhint">[/] search</span>
      </div>
      <ErrorLine error={act.error} />
      {entries && shown.length === 0 && <Empty title={entries.length ? "No entries match." : "No entries yet."} hint={entries.length ? "Try another filter, or load older entries." : undefined} />}
      {shown.map((e) => (
        <details key={e.seq} className="more co-line co-audit">
          <summary>
            <span className="muted">{when(e.ts_ms)}</span> · <span className={e.actor_kind === "agent" ? "vio" : ""}>{actor(e)}</span> {e.action.replace(/_/g, " ")}
            {e.target && <span className="muted"> {names.get(e.target) ?? e.target}</span>}
          </summary>
          <pre className="code">{JSON.stringify(e.detail, null, 2)}</pre>
        </details>
      ))}
      <div className="co-line">
        {entries === null ? <span className="muted">Loading…</span> : more
          ? <Button disabled={act.busy} onClick={() => load(entries)}>Load older</Button>
          : <span className="muted">No older entries.</span>}
      </div>
    </SectionPane>
  );
}
