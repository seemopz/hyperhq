import type { ReactNode } from "react";

/// A small Markdown preview for result files agents write (spec §12). It builds React elements, never
/// HTML, so nothing in the file can run script; links only for http(s) and mailto.
/// shortcut: no tables, nested lists or images; switch to a full parser if reports need them.
export function Markdown({ text }: { text: string }) {
  if (text.length > MAX_PREVIEW) return <pre className="doc">{text}</pre>;
  return <div className="markdown">{blocks(text)}</div>;
}

/// Larger files are shown as plain text.
const MAX_PREVIEW = 200_000;

function blocks(text: string): ReactNode[] {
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
    const item = /^\s*([-*+]|\d+[.)])\s+/;
    if (item.test(line)) {
      const ordered = /^\s*\d/.test(line);
      const items: string[] = [];
      for (; i < lines.length && item.test(lines[i]); i++) items.push(lines[i].replace(item, ""));
      const children = items.map((t, n) => <li key={n}>{inline(t)}</li>);
      out.push(ordered ? <ol key={out.length}>{children}</ol> : <ul key={out.length}>{children}</ul>);
      continue;
    }
    if (line.startsWith(">")) {
      const quote: string[] = [];
      for (; i < lines.length && lines[i].startsWith(">"); i++) quote.push(lines[i].replace(/^>\s?/, ""));
      out.push(<blockquote key={out.length}>{blocks(quote.join("\n"))}</blockquote>);
      continue;
    }
    if (line.trim() === "") {
      i++;
      continue;
    }
    const para: string[] = [];
    for (; i < lines.length && lines[i].trim() !== "" && !/^(\s*(```|~~~)|#{1,6}\s|>|\s*([-*+]|\d+[.)])\s)/.test(lines[i]); i++) {
      para.push(lines[i]);
    }
    if (para.length === 0) para.push(lines[i++]);
    out.push(<p key={out.length}>{inline(para.join(" "))}</p>);
  }
  return out;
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
