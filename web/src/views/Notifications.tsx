import { useState } from "react";
import { api } from "../api";
import { usePoll } from "../poll";
import { Button, Card, ErrorLine, Page, PageHeader, Row, Rows, Section, useAction } from "./common";

type Kind = "webhook" | "telegram" | "email" | "push";

interface Channel {
  id: string;
  kind: Kind;
  enabled: boolean;
  url?: string;
  chat_id?: string;
  address?: string;
}

const FIELDS: Record<Kind, { key: string; label: string; placeholder: string; secret?: boolean }[]> = {
  push: [],
  telegram: [{ key: "chat_id", label: "Chat id", placeholder: "e.g. 123456789 (ask the bot)" }],
  email: [{ key: "address", label: "Address", placeholder: "you@example.org" }],
  webhook: [
    { key: "url", label: "URL", placeholder: "https://…" },
    { key: "secret", label: "Signing secret (at least 16 characters)", placeholder: "kept write-only", secret: true },
  ],
};

const TITLES: Record<Kind, string> = { push: "Push to browsers and phones", telegram: "Telegram", email: "E-mail", webhook: "Webhook" };

/// Where HyperHQ tells you that something waits for you (spec §12).
export function Notifications() {
  const { data, error, reload } = usePoll(
    () => api<{ available: Kind[]; channels: Channel[] }>("GET", "/api/me/channels"),
    0,
    [],
  );
  return (
    <Page kind="settings">
      <PageHeader title="Notifications" meta="Questions, approvals and tasks for you also reach you here. The same item is sent at most once an hour." />
      <ErrorLine error={error} />
      {data?.available.map((k) =>
        k === "push" ? (
          <PushForm key={k} devices={data.channels.filter((c) => c.kind === k)} done={reload} />
        ) : (
          <ChannelForm key={k} kind={k} current={data.channels.find((c) => c.kind === k)} done={reload} />
        ),
      )}
      <PasswordForm />
    </Page>
  );
}

/// Changes the local password; people who sign in through LDAP change it there.
function PasswordForm() {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [saved, setSaved] = useState(false);
  const act = useAction();
  const submit = () => {
    setSaved(false);
    act.run(() => api("POST", "/auth/password", { current, new: next }), () => { setCurrent(""); setNext(""); setSaved(true); });
  };
  return (
    <Section title="Password">
      <Card onSubmit={submit}>
        <label>Current password<input type="password" autoComplete="current-password" value={current} onChange={(e) => setCurrent(e.target.value)} required /></label>
        <label>New password (at least 12 characters)
          <input type="password" autoComplete="new-password" minLength={12} value={next} onChange={(e) => setNext(e.target.value)} required />
        </label>
        <ErrorLine error={act.error} />
        {saved && <p className="hint">Changed. Your other sessions were logged out.</p>}
        <Button variant="primary" type="submit" disabled={act.busy}>Change password</Button>
      </Card>
    </Section>
  );
}

function urlKey(b64: string): ArrayBuffer {
  const raw = atob(b64.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (b64.length % 4)) % 4));
  return Uint8Array.from(raw, (c) => c.charCodeAt(0)).buffer;
}

/// Web Push, one subscription per browser or phone the person enabled.
function PushForm({ devices, done }: { devices: Channel[]; done: () => void }) {
  const act = useAction();
  const [tested, setTested] = useState(false);
  const supported = "serviceWorker" in navigator && "PushManager" in window;
  const enable = () =>
    act.run(async () => {
      if ((await Notification.requestPermission()) !== "granted") throw new Error("notifications are blocked in this browser");
      const reg = await navigator.serviceWorker.register("/sw.js");
      const { key } = await api<{ key: string }>("GET", "/api/push/key");
      const sub = (await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: urlKey(key) })).toJSON();
      await api("PUT", "/api/me/channels/push", {
        channel: { kind: "push", endpoint: sub.endpoint, p256dh: sub.keys?.p256dh, auth: sub.keys?.auth },
      });
    }, done);
  return (
    <Section title={TITLES.push}>
      <Card>
        {!supported && <p className="hint">This browser cannot receive push messages.</p>}
        <Rows>
          {devices.map((d, i) => (
            <Row key={d.id} title={`Device ${i + 1}`} trailing={<>
              <Button size="sm" disabled={act.busy} onClick={() => act.run(() => api("POST", `/api/me/channels/${d.id}/test`), () => setTested(true))}>Send test</Button>
              <Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => api("DELETE", `/api/me/channels/${d.id}`), done)}>Remove</Button>
            </>} />
          ))}
        </Rows>
        <ErrorLine error={act.error} />
        {tested && !act.error && <p className="hint">Test sent.</p>}
        <Button variant="primary" disabled={act.busy || !supported} onClick={enable}>Enable on this device</Button>
      </Card>
    </Section>
  );
}

function ChannelForm({ kind, current, done }: { kind: Kind; current?: Channel; done: () => void }) {
  const [values, setValues] = useState<Record<string, string>>({});
  const [tested, setTested] = useState(false);
  const act = useAction();
  const path = `/api/me/channels/${kind}`;
  const value = (key: string) => values[key] ?? (current?.[key as keyof Channel] as string | undefined) ?? "";
  const save = () => {
    const channel = Object.fromEntries(FIELDS[kind].map((f) => [f.key, value(f.key)]));
    act.run(() => api("PUT", path, { channel: { kind, ...channel }, enabled: current?.enabled ?? true }), () => { setValues({}); done(); });
  };
  return (
    <Section title={TITLES[kind]} actions={current && (
      <label className="inline">
        <input type="checkbox" checked={current.enabled} disabled={act.busy || kind === "webhook"}
          onChange={(e) => act.run(() => api("PUT", path, { channel: { ...current, enabled: undefined, id: undefined }, enabled: e.target.checked }), done)} />
        On
      </label>
    )}>
      <Card onSubmit={save}>
        {FIELDS[kind].map((f) => (
          <label key={f.key}>{f.label}
            <input type={f.secret ? "password" : "text"} autoComplete="off" value={value(f.key)} placeholder={f.placeholder}
              onChange={(e) => setValues({ ...values, [f.key]: e.target.value })} required />
          </label>
        ))}
        <ErrorLine error={act.error} />
        {tested && !act.error && <p className="hint">Test sent.</p>}
        <div className="row wrap">
          <Button variant="primary" type="submit" disabled={act.busy}>Save</Button>
          {current && <Button disabled={act.busy} onClick={() => act.run(() => api("POST", `${path}/test`), () => setTested(true))}>Send test</Button>}
          {current && <Button variant="danger" size="sm" disabled={act.busy} onClick={() => act.run(() => api("DELETE", path), done)}>Remove</Button>}
        </div>
      </Card>
    </Section>
  );
}
