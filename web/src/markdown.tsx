import { Fragment, type CSSProperties, type ReactNode } from "react";

/// A small Markdown renderer for what agents write: result files (spec §12), pages, comments and chat
/// messages. It builds React elements, never HTML, so nothing in the text can run script; links only
/// for http(s) and mailto. `breaks`: a single newline is a line break, as people type in a chat.
/// shortcut: no images or HTML; switch to a full parser if reports need them.
export function Markdown({ text, breaks = false }: { text: string; breaks?: boolean }) {
  if (text.length > MAX_PREVIEW) return <pre className="doc">{text}</pre>;
  return <div className="markdown">{blocks(text, breaks)}</div>;
}

/// Larger files are shown as plain text.
const MAX_PREVIEW = 200_000;

function blocks(text: string, breaks: boolean): ReactNode[] {
  const lines = text.replace(/\r\n?/g, "\n").split("\n");
  const out: ReactNode[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const fence = line.match(/^\s*(```|~~~)/);
    if (fence) {
      const body: string[] = [];
      for (i++; i < lines.length && !lines[i].trim().startsWith(fence[1]); i++) body.push(lines[i]);
      i++;
      out.push(<pre key={out.length}><code>{body.join("\n")}</code></pre>);
      continue;
    }
    // Linear patterns only: an agent wrote this file, and a backtracking regex could hang the tab.
    const h = line.match(/^(#{1,6})\s+(.*)$/);
    if (h) {
      const Tag = `h${Math.min(6, h[1].length + 2)}` as "h3";
      let end = h[2].length;
      while (end > 0 && (h[2][end - 1] === "#" || h[2][end - 1].trim() === "")) end--;
      out.push(<Tag key={out.length}>{inline(h[2].slice(0, end))}</Tag>);
      i++;
      continue;
    }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
      out.push(<hr key={out.length} />);
      i++;
      continue;
    }
    if (ITEM.test(line)) {
      const items: Item[] = [];
      while (i < lines.length) {
        const m = lines[i].match(ITEM);
        if (m) {
          const indent = lines[i].length - lines[i].trimStart().length;
          const num = /\d/.test(m[1]) ? parseInt(m[1], 10) : undefined;
          items.push({ indent, ordered: num !== undefined, start: num, text: lines[i].slice(m[0].length) });
          i++;
        } else if (/^\s+\S/.test(lines[i])) {
          // An indented line right below an item continues its text.
          items[items.length - 1].text += " " + lines[i].trim();
          i++;
        } else if (lines[i].trim() === "") {
          // Blank lines between items keep one list (and its numbering); otherwise the list ends.
          let j = i;
          while (j < lines.length && lines[j].trim() === "") j++;
          if (j < lines.length && ITEM.test(lines[j])) i = j;
          else break;
        } else break;
      }
      for (let at = 0; at < items.length;) {
        const [node, next] = list(items, at, out.length);
        out.push(node);
        at = next;
      }
      continue;
    }
    if (tableAt(lines, i)) {
      const head = cells(lines[i]);
      const align = cells(lines[i + 1]).map(alignOf);
      const rows: string[][] = [];
      for (i += 2; i < lines.length && lines[i].includes("|") && lines[i].trim() !== ""; i++) rows.push(cells(lines[i]));
      const style = (n: number): CSSProperties | undefined => (align[n] ? { textAlign: align[n] } : undefined);
      out.push(
        <div key={out.length} className="md-table">
          <table>
            <thead><tr>{head.map((c, n) => <th key={n} style={style(n)}>{inline(c)}</th>)}</tr></thead>
            <tbody>{rows.map((r, k) => <tr key={k}>{head.map((_, n) => <td key={n} style={style(n)}>{inline(r[n] ?? "")}</td>)}</tr>)}</tbody>
          </table>
        </div>,
      );
      continue;
    }
    if (line.startsWith(">")) {
      const quote: string[] = [];
      for (; i < lines.length && lines[i].startsWith(">"); i++) quote.push(lines[i].replace(/^>\s?/, ""));
      out.push(<blockquote key={out.length}>{blocks(quote.join("\n"), breaks)}</blockquote>);
      continue;
    }
    if (line.trim() === "") {
      i++;
      continue;
    }
    const para: string[] = [];
    for (; i < lines.length && lines[i].trim() !== "" && !/^(\s*(```|~~~)|#{1,6}\s|>|\s*([-*+]|\d+[.)])\s)/.test(lines[i]) && !tableAt(lines, i); i++) {
      para.push(lines[i]);
    }
    if (para.length === 0) para.push(lines[i++]);
    out.push(<p key={out.length}>{breaks ? para.map((l, n) => <Fragment key={n}>{n > 0 && <br />}{inline(l)}</Fragment>) : inline(para.join(" "))}</p>);
  }
  return out;
}

const ITEM = /^\s*([-*+]|\d+[.)])\s+/;

/// `start`: the number of an ordered item, so a list that begins at 3 is shown from 3.
interface Item { indent: number; ordered: boolean; start?: number; text: string }

/// One list from `items[from]` on: deeper items nest below the item before them; a shallower item or
/// one of the other kind (`-` vs `1.`) ends it.
function list(items: Item[], from: number, key: number): [ReactNode, number] {
  const base = items[from].indent;
  const entries: { text: string; nested: ReactNode[] }[] = [];
  let i = from;
  const ordered = items[from].ordered;
  while (i < items.length && items[i].indent >= base) {
    if (items[i].indent === base && entries.length > 0 && items[i].ordered !== ordered) break;
    if (items[i].indent === base || entries.length === 0) {
      entries.push({ text: items[i].text, nested: [] });
      i++;
    } else {
      const [node, next] = list(items, i, entries[entries.length - 1].nested.length);
      entries[entries.length - 1].nested.push(node);
      i = next;
    }
  }
  const children = entries.map((e, n) => <li key={n}>{inline(e.text)}{e.nested}</li>);
  const start = items[from].start;
  return [ordered ? <ol key={key} start={start !== 1 ? start : undefined}>{children}</ol> : <ul key={key}>{children}</ul>, i];
}

/// The cells of a table row: outer pipes are optional, `\|` is a pipe inside a cell.
function cells(line: string): string[] {
  let s = line.trim();
  if (s.startsWith("|")) s = s.slice(1);
  if (s.endsWith("|") && !s.endsWith("\\|")) s = s.slice(0, -1);
  return s.split(/(?<!\\)\|/).map((c) => c.trim().replace(/\\\|/g, "|"));
}

const alignOf = (sep: string): CSSProperties["textAlign"] =>
  sep.endsWith(":") ? (sep.startsWith(":") ? "center" : "right") : sep.startsWith(":") ? "left" : undefined;

/// A table starts at a row with pipes followed by a separator row (`| --- | :-: |`) with as many cells.
function tableAt(lines: string[], i: number): boolean {
  const sep = lines[i + 1];
  if (!lines[i].includes("|") || sep === undefined || !sep.includes("-")) return false;
  const marks = cells(sep);
  return marks.every((c) => /^:?-+:?$/.test(c)) && marks.length === cells(lines[i]).length;
}

const SAFE_URL = /^(https?:|mailto:)/i;

/// `code`, **strong**, *em* / _em_ and [links](https://…); everything else stays text.
export function inline(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  // Every span is bounded, so text without closing marks costs at most 500 steps per mark.
  const re = /`([^`]{1,500})`|\*\*([^*]{1,500})\*\*|(?<![\w*])\*(?![\s*])([^*]{1,500})\*(?!\w)|(?<!\w)_(?!\s)([^_]{1,500})_(?!\w)|\[([^\]]{1,500})\]\(([^)\s]{1,2000})\)/g;
  let last = 0;
  for (let m = re.exec(text); m; m = re.exec(text)) {
    if (m.index > last) out.push(text.slice(last, m.index));
    const k = out.length;
    if (m[1] !== undefined) out.push(<code key={k}>{m[1]}</code>);
    else if (m[2] !== undefined) out.push(<strong key={k}>{inline(m[2])}</strong>);
    else if (m[3] !== undefined || m[4] !== undefined) out.push(<em key={k}>{inline(m[3] ?? m[4])}</em>);
    else if (SAFE_URL.test(m[6])) out.push(<a key={k} href={m[6]} target="_blank" rel="noopener noreferrer">{inline(m[5])}</a>);
    else out.push(m[0]);
    last = re.lastIndex;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}
