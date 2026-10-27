// Turns stored stream-json lines into what a person wants to read while a run works.

export interface Line {
  kind: "text" | "tool" | "result" | "error" | "info";
  text: string;
}

function blocks(v: any): any[] {
  return Array.isArray(v?.message?.content) ? v.message.content : [];
}

export function describe(raw: string): Line[] {
  let v: any;
  try {
    v = JSON.parse(raw);
  } catch {
    return [];
  }
  switch (v?.type) {
    case "assistant": {
      if (v.error) return [{ kind: "error", text: `API error: ${v.error}` }];
      return blocks(v).flatMap((b): Line[] => {
        if (b.type === "text" && b.text?.trim()) return [{ kind: "text", text: b.text }];
        if (b.type === "tool_use") {
          const input = b.input?.command ?? b.input?.file_path ?? b.input?.description ?? "";
          return [{ kind: "tool", text: `${b.name}${input ? `: ${String(input).slice(0, 200)}` : ""}` }];
        }
        return [];
      });
    }
    case "user":
      // Tool results, shortened: enough to follow what the agent saw.
      return blocks(v)
        .filter((b) => b.type === "tool_result")
        .map((b): Line => {
          const c = typeof b.content === "string" ? b.content : JSON.stringify(b.content ?? "");
          return { kind: b.is_error ? "error" : "info", text: `→ ${c.slice(0, 300)}${c.length > 300 ? "…" : ""}` };
        });
    case "result":
      return [
        {
          kind: v.subtype === "success" && !v.is_error ? "result" : "error",
          text: v.result ? String(v.result) : `Run ended: ${v.subtype}`,
        },
      ];
    case "rate_limit_event":
      return v.rate_limit_info?.status && v.rate_limit_info.status !== "allowed"
        ? [{ kind: "error", text: "Rate limit reached" }]
        : [];
    case "system":
      return v.subtype === "init" ? [{ kind: "info", text: `Started (${v.model ?? "model"})` }] : [];
    default:
      return [];
  }
}
