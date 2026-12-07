import { co, type Agent, type Member } from "../api";
import { chatItems, type ChatMsg, type ChatStep } from "../chat";
import { useHotkeys } from "../hotkeys";
import { href } from "../router";
import { usePoll } from "../poll";
import { Avatar, Button, Empty, ErrorLine, Key, Leader, Pane, useAction, useDraft, when } from "./common";
import { Composer, Fold, Thread, type Msg } from "./Task";

interface Chat { id: string; agent_id: string; created_by: string; title: string; task_id: string | null; created_ms: number; updated_ms: number }
interface ChatData { chat: Chat; messages: ChatMsg[]; steps?: ChatStep[]; live: boolean }
interface Usage { key: string | null; tokens: number }

const STARTERS = ["What are you working on?", "What would you do next?"];

/// A live conversation with one agent (spec §6.8): the chat pane, and beside it the agent, its earlier chats and the others.
export function ChatView({ id }: { id: string }) {
  const call = co;
  const { data, error, reload } = usePoll(() => call("GET", `/chats/${id}`) as Promise<ChatData>, 1000, [id]);
  const side = usePoll(
    async () => {
      const d = new Date();
      const month = `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
      const [agents, chats, members, me, usage] = await Promise.all([
        call("GET", "/agents") as Promise<Agent[]>,
        (call("GET", "/chats") as Promise<Chat[]>).catch(() => [] as Chat[]),
        (call("GET", "/members") as Promise<Member[]>).catch(() => [] as Member[]),
        (call("GET", "/me") as Promise<{ user_id: string }>).catch(() => null),
        (call("GET", `/usage?month=${month}`) as Promise<{ agents: Usage[] }>).catch(() => null),
      ]);
      return { agents, chats, members, me: me?.user_id ?? null, usage: usage?.agents ?? null };
    },
    15_000,
    [],
  );
  const [text, setText] = useDraft(`chat:${id}`);
  const act = useAction();
  const back = href({ view: "agents" });
  useHotkeys([
    { key: "i", text: "write", status: true, run: () => document.querySelector<HTMLTextAreaElement>("[data-composer]")?.focus() },
    { key: "esc", text: "agents", status: true, run: () => (location.hash = back) },
  ]);

  if (!data) {
    return error ? (
      <Pane title="chat" h1 className="full"><Empty title={error} action={<a className="btn" href={back}>← agents</a>} /></Pane>
    ) : null;
  }
  const { chat, live } = data;
  const agents = side.data?.agents ?? [];
  const agent = agents.find((a) => a.id === chat.agent_id);
  const name = agent?.name ?? "agent";
  const people = new Map(side.data?.members.map((m) => [m.user_id, m.name]));
  const items = chatItems(data.messages, data.steps ?? [], live);
  const msgs: Msg[] = items.map((x) => {
    if ("steps" in x) {
      return { id: x.id, who: `@${name}`, agent: true, me: false, ms: x.steps[0].created_ms, body: "", steps: x.steps, working: x.working };
    }
    const m = x.msg;
    const me = m.role !== "agent" && m.author_id === side.data?.me;
    const who = m.role === "agent" ? `@${name}` : me ? "you" : people.get(m.author_id ?? "") ?? "a person";
    return { id: m.id, who, agent: m.role === "agent", me, ms: m.created_ms, body: m.body };
  });
  const last = data.messages[data.messages.length - 1];
  const answering = live && last && last.role !== "agent";
  const working = answering && "steps" in (items[items.length - 1] ?? {});
  const paused = !!agent?.paused;
  const go = (c: { id: string }) => (location.hash = href({ view: "chat", id: c.id }));
  const open = (to: string) => act.run(async () => {
    // The newest chat with that agent, else a new one: an ended chat starts again with its history.
    const newest = side.data?.chats.filter((c) => c.agent_id === to).sort((a, b) => b.updated_ms - a.updated_ms)[0];
    go(newest ?? (await call("POST", "/chats", { agent_id: to })));
  });
  const earlier = (side.data?.chats ?? []).filter((c) => c.agent_id === chat.agent_id).sort((a, b) => b.updated_ms - a.updated_ms);
  const tokens = side.data?.usage?.find((u) => u.key === chat.agent_id)?.tokens;

  const head = (
    <header className="row wrap chathead">
      <Avatar name={name} agent size={28} />
      <h1><span className="sr">Chat with </span>@{name}</h1>
      {paused ? <span className="chip warn">paused</span> : live ? <span className="chip tk-live"><span aria-hidden="true">●</span> live</span> : <span className="chip">{data.messages.length ? "ended" : "new"}</span>}
      <span className="chatacts">
        {chat.task_id ? <a className="btn" href={href({ view: "task", id: chat.task_id })}>Open task</a> : (
          <Button disabled={act.busy} onClick={() => act.run(async () => {
            const t = await call("POST", `/chats/${id}/task`);
            location.hash = href({ view: "task", id: t.id });
          })}>Turn into task</Button>
        )}
        {live && <Button disabled={act.busy} onClick={() => act.run(() => call("POST", `/chats/${id}/close`), reload)}>End chat</Button>}
        <Button disabled={act.busy} onClick={() => act.run(async () => go(await call("POST", "/chats", { agent_id: chat.agent_id })))}>New chat</Button>
        <a className="back" href={back}><Key k="esc" /> ← agents</a>
      </span>
    </header>
  );
  const note = paused
    ? <p className="muted tk-note">@{name} is paused and does not answer chats. <a className="vio" href={href({ view: "agent", id: chat.agent_id })}>Open the agent</a> to resume it.</p>
    : !live && data.messages.length > 0 ? <p className="muted tk-note">This chat has ended. Your next message starts it again, with the history.</p> : null;
  const starters = !paused && !data.messages.some((m) => m.role !== "agent") && (
    <div className="row wrap starters" role="group" aria-label="Suggestions">
      {STARTERS.map((q) => (
        <Button key={q} size="sm" onClick={() => {
          setText(q);
          requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>("[data-composer]")?.focus());
        }}>{q}</Button>
      ))}
    </div>
  );

  return (
    <>
      <Pane name="chat" title={`chat · @${name}`} className="flush grow chatpane">
        {head}
        <ErrorLine error={error ?? act.error} />
        <Thread msgs={msgs} typing={answering ? `@${name} is ${working ? "working" : "answering"}…` : null}
          empty={<p className="muted">Ask @{name} anything about its work, or describe a task. You see its steps while it works; the answer comes once it is done.</p>} />
        {note}
        {starters}
        <Composer value={text} onChange={setText} placeholder="Message" send={(body) => call("POST", `/chats/${id}/messages`, { body })} onSent={reload} />
      </Pane>
      <div className="col side chatside">
        <Pane name="agent" title={`@${name}`}>
          <Fold summary={`about @${name}`} className="stack gap6">
            <Leader label="status">{paused ? <span className="warn">paused</span> : "active"}</Leader>
            {(agent?.title || agent?.role) && <Leader label="role">{agent.title || agent.role}</Leader>}
            {agent && <Leader label="model">{agent.model}</Leader>}
            <Leader label="tokens this month">{tokens === undefined ? (side.data?.usage ? "0" : "not available") : tokens.toLocaleString()}</Leader>
            <a className="vio" href={href({ view: "agent", id: chat.agent_id })}>Open agent settings →</a>
          </Fold>
        </Pane>
        <Pane name="chats" title={`chats ${earlier.length}`} className="flush">
          <Fold summary={`${earlier.length} chat${earlier.length === 1 ? "" : "s"} with @${name}`} className="list">
            {earlier.map((c) => (
              <a key={c.id} className="item" href={href({ view: "chat", id: c.id })} aria-current={c.id === id}>
                <span className="fill">{c.title || "untitled chat"}<br /><span className="muted">{when(c.updated_ms)}</span></span>
              </a>
            ))}
          </Fold>
        </Pane>
        {agents.length > 1 && (
          <Pane name="others" title="chat with" className="flush">
            <Fold summary="other agents" className="list">
              {agents.filter((a) => a.id !== chat.agent_id).map((a) => (
                <button key={a.id} type="button" className="item" disabled={act.busy} onClick={() => open(a.id)}>
                  <Avatar name={a.name} agent size={21} />
                  <span className="fill">@{a.name}</span>
                  {a.paused && <span className="warn">paused</span>}
                </button>
              ))}
            </Fold>
          </Pane>
        )}
      </div>
    </>
  );
}
