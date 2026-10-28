import { useState } from "react";
import { api } from "../api";
import { usePoll } from "../poll";
import { ErrorLine, useAction } from "./common";

type Kind = "webhook" | "telegram" | "email";

interface Channel {
  kind: Kind;
  enabled: boolean;
  url?: string;
  chat_id?: string;
  address?: string;
}

const FIELDS: Record<Kind, { key: string; label: string; placeholder: string; secret?: boolean }[]> = {
  telegram: [{ key: "chat_id", label: "Chat id", placeholder: "e.g. 123456789 (ask the bot)" }],
  email: [{ key: "address", label: "Address", placeholder: "you@example.org" }],
  webhook: [
    { key: "url", label: "URL", placeholder: "https://…" },
    { key: "secret", label: "Signing secret (at least 16 characters)", placeholder: "kept write-only", secret: true },
  ],
};

const TITLES: Record<Kind, string> = { telegram: "Telegram", email: "E-mail", webhook: "Webhook" };

/// Where GuildHQ tells you that something waits for you (spec §12).
export function Notifications() {
  const { data, error, reload } = usePoll(
    () => api<{ available: Kind[]; channels: Channel[] }>("GET", "/api/me/channels"),
    0,
    [],
  );
  return (
    <section>
      <h2>Notifications</h2>
      <p className="muted">Questions, approvals and tasks for you also reach you here. The same item is sent at most once an hour.</p>
      <ErrorLine error={error} />
      {data?.available.map((k) => (
        <ChannelForm key={k} kind={k} current={data.channels.find((c) => c.kind === k)} done={reload} />
      ))}
    </section>
  );
}

function ChannelForm({ kind, current, done }: { kind: Kind; current?: Channel; done: () => void }) {
  const [values, setValues] = useState<Record<string, string>>({});
  const [tested, setTested] = useState(false);
  const act = useAction();
  const path = `/api/me/channels/${kind}`;
  const value = (key: string) => values[key] ?? (current?.[key as keyof Channel] as string | undefined) ?? "";
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    const channel = Object.fromEntries(FIELDS[kind].map((f) => [f.key, value(f.key)]));
    act.run(() => api("PUT", path, { channel: { kind, ...channel }, enabled: current?.enabled ?? true }), () => { setValues({}); done(); });
  };
  return (
    <form className="card form" onSubmit={save}>
      <div className="row">
        <strong>{TITLES[kind]}</strong>
        {current && (
          <label className="inline small">
            <input type="checkbox" checked={current.enabled} disabled={act.busy || kind === "webhook"}
              onChange={(e) => act.run(() => api("PUT", path, { channel: { ...current, enabled: undefined }, enabled: e.target.checked }), done)} />
            on
          </label>
        )}
      </div>
      {FIELDS[kind].map((f) => (
        <label key={f.key}>{f.label}
          <input type={f.secret ? "password" : "text"} autoComplete="off" value={value(f.key)} placeholder={f.placeholder}
            onChange={(e) => setValues({ ...values, [f.key]: e.target.value })} required />
        </label>
      ))}
      <ErrorLine error={act.error} />
      {tested && !act.error && <p className="small">Test sent.</p>}
      <div className="row wrap">
        <button type="submit" disabled={act.busy}>Save</button>
        {current && <button type="button" disabled={act.busy} onClick={() => act.run(() => api("POST", `${path}/test`), () => setTested(true))}>Send a test</button>}
        {current && <button type="button" className="link" disabled={act.busy} onClick={() => act.run(() => api("DELETE", path), done)}>Remove</button>}
      </div>
    </form>
  );
}
