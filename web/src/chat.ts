// A live chat as a thread: the messages, and between them what the agent did on its way to an answer.

export interface ChatMsg { id: string; role: string; author_id: string | null; body: string; created_ms: number }
/// A text the agent wrote between tool calls, or a tool call ("Bash(ls)"), from the worker's `chat_steps`.
export interface ChatStep { id: string; run_id: string; kind: "text" | "tool"; body: string; created_ms: number }

export type ChatItem =
  | { msg: ChatMsg }
  /// Steps in a row. `working`: the chat is live and their answer has not come yet.
  | { id: string; steps: ChatStep[]; working: boolean };

/// Messages and steps in time order; on the same millisecond a person's message comes first and an answer last.
/// Steps in a row form one group. The last text of a group that the answer after it repeats is left out.
export function chatItems(messages: ChatMsg[], steps: ChatStep[], live: boolean): ChatItem[] {
  const rank = (x: ChatMsg | ChatStep) => ("kind" in x ? 1 : x.role === "agent" ? 2 : 0);
  const all = [...messages, ...steps].sort((a, b) => a.created_ms - b.created_ms || rank(a) - rank(b));
  const out: ChatItem[] = [];
  let group: ChatStep[] = [];
  const flush = (answer: ChatMsg | null) => {
    const last = group[group.length - 1];
    if (answer?.role === "agent" && last?.kind === "text" && answer.body.trim().startsWith(last.body.replace(/…$/, ""))) group.pop();
    if (group.length) out.push({ id: `steps:${group[0].id}`, steps: group, working: !answer && live });
    group = [];
  };
  for (const x of all) {
    if ("kind" in x) {
      group.push(x);
    } else {
      flush(x);
      out.push({ msg: x });
    }
  }
  flush(null);
  return out;
}

/// "mcp__hyperhq__get_task(…)" reads as "hyperhq · get_task(…)".
export const toolLabel = (body: string) => body.replace(/^mcp__(.+?)__/, "$1 · ");
