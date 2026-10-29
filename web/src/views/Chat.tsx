import { useEffect, useRef, useState } from "react";
import { co } from "../api";
import { href } from "../router";
import { usePoll } from "../poll";
import { ErrorLine, useAction, when } from "./common";

interface Msg { id: string; role: string; body: string; created_ms: number }
interface ChatData { chat: { id: string; agent_id: string; title: string; task_id: string | null }; messages: Msg[]; live: boolean }

/// A live conversation with one agent (spec §6.8).
export function ChatView({ slug, id }: { slug: string; id: string }) {
  const call = co(slug);
  const { data, error, reload } = usePoll(() => call("GET", `/chats/${id}`) as Promise<ChatData>, 1000, [slug, id]);
  const [text, setText] = useState("");
  const act = useAction();
  const end = useRef<HTMLDivElement>(null);
  useEffect(() => {
    end.current?.scrollIntoView({ block: "end" });
  }, [data?.messages.length]);
  const send = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(() => call("POST", `/chats/${id}/messages`, { body: text }), () => {
      setText("");
      reload();
    });
  };
  const waiting = data && data.messages.length > 0 && data.messages[data.messages.length - 1].role === "user";
  return (
    <section>
      <p><a className="back" href={href({ view: "agents", slug })}>← Agents</a></p>
      <div className="row wrap">
        <h2>{data?.chat.title || "New chat"}</h2>
        <span className="spacer" />
        {data?.live && <span className="badge b-running">live</span>}
        {data?.chat.task_id ? (
          <a href={href({ view: "task", slug, id: data.chat.task_id })}>Task →</a>
        ) : (
          <button className="link" disabled={act.busy} onClick={() => act.run(async () => {
            const t = await call("POST", `/chats/${id}/task`);
            location.hash = href({ view: "task", slug, id: t.id });
          })}>Turn into task</button>
        )}
        {data?.live && <button className="link" disabled={act.busy} onClick={() => act.run(() => call("POST", `/chats/${id}/close`), reload)}>End chat</button>}
      </div>
      <ErrorLine error={error ?? act.error} />
      <ol className="thread chat">
        {data?.messages.map((m) => (
          <li key={m.id} className={`comment a-${m.role === "agent" ? "agent" : "human"}`}>
            <div className="bubble">
              <div className="muted small">{m.role === "agent" ? "agent" : "you"} · {when(m.created_ms)}</div>
              <div className="pre">{m.body}</div>
            </div>
          </li>
        ))}
        {waiting && <li className="muted small" aria-live="polite">The agent is answering…</li>}
      </ol>
      <div ref={end} />
      <form onSubmit={send} className="form">
        <label className="sr-only" htmlFor="chat-input">Message</label>
        <textarea id="chat-input" rows={3} value={text} onChange={(e) => setText(e.target.value)} required placeholder="Message" />
        <button type="submit" disabled={act.busy}>Send</button>
      </form>
    </section>
  );
}
