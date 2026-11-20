import { useEffect, useState, type ReactNode } from "react";
import { api } from "../api";
import { useHotkeys } from "../hotkeys";
import { usePoll } from "../poll";
import { Button, Empty, ErrorLine, Field, Leader, Modal, Pane, useAction, useToast } from "./common";
import "./Notifications.css";

export type Kind = "webhook" | "telegram" | "email" | "push";
type Chan = Exclude<Kind, "push">;

export interface Channel {
  id: string;
  kind: Kind;
  enabled: boolean;
  url?: string;
  chat_id?: string;
  address?: string;
  endpoint?: string;
  verified?: boolean;
}

interface Input {
  key: "url" | "chat_id" | "address" | "secret";
  label: string;
  type?: string;
  pattern?: string;
  minLength?: number;
  inputMode?: "numeric";
  autoComplete?: string;
  placeholder?: string;
  hint?: string;
}

const FIELDS: Record<Exclude<Chan, "telegram">, Input[]> = {
  email: [{ key: "address", label: "Address", type: "email", autoComplete: "email", placeholder: "you@example.org" }],
  webhook: [
    { key: "url", label: "URL", type: "url", pattern: "https://.+", placeholder: "https://", hint: "https only, on a public host." },
    { key: "secret", label: "Signing secret", type: "password", minLength: 16 },
  ],
};

export const TITLES: Record<Kind, string> = { push: "Push", telegram: "Telegram", email: "E-mail", webhook: "Webhook" };
const TODO: Record<Exclude<Chan, "telegram">, string> = { email: "Enter your address.", webhook: "Save a URL and a signing secret." };

/// What a channel's legend and the summary say about it.
export function channelState(c: Channel | undefined): [string, string] {
  return !c ? ["not set up", "muted"] : c.enabled ? ["on", "vio"] : ["off", "muted"];
}

/// Where HyperHQ tells you that something waits for you (spec §12).
export function Notifications() {
  const { data, error, reload } = usePoll(
    () => api<{ available: Kind[]; channels: Channel[] }>("GET", "/api/me/channels"),
    0,
    [],
  );
  const toast = useToast();
  const [editing, setEditing] = useState<Exclude<Chan, "telegram"> | null>(null);
  const chans = (data?.available ?? []).filter((k): k is Chan => k !== "push");
  const find = (k: Kind) => data?.channels.find((c) => c.kind === k);
  const devices = data?.channels.filter((c) => c.kind === "push") ?? [];
  useHotkeys(chans.length ? [{
    key: "e", text: "edit channel", status: true,
    run: () => {
      const p = document.activeElement?.closest<HTMLElement>("[data-pane]")?.dataset.pane as Chan | undefined;
      if (p === "telegram") toast("Telegram is linked from its pane, there is nothing to edit.");
      else if (p && chans.includes(p)) setEditing(p);
      else toast("Go to a channel with [ or ], then press e.");
    },
  }] : []);

  const summary: ReactNode[] = [];
  if (data?.available.includes("push")) {
    summary.push(<>push <span className={devices.length ? "vio" : "muted"}>{devices.length ? `${devices.length} device${devices.length > 1 ? "s" : ""}` : "no device"}</span></>);
  }
  for (const k of chans) {
    const [st, cls] = channelState(find(k));
    summary.push(<>{TITLES[k].toLowerCase()} <span className={cls}>{st}</span></>);
  }
  return (
    <>
      <Pane name="head" h1 title="notifications" className="full">
        <p className="muted">Questions, approvals and tasks for you also reach you here. The same item is sent at most once an hour.</p>
        <ErrorLine error={error} />
        {summary.length > 0 && <p>{summary.map((s, i) => <span key={i}>{i > 0 && " · "}{s}</span>)}</p>}
        {data && !data.available.length && <p className="muted">No channel is set up on this instance yet: the Owner sets them up on the System page.</p>}
      </Pane>
      {data?.available.includes("push") && <PushPane devices={devices} done={reload} />}
      {chans.map((k) => <ChannelPane key={k} kind={k} current={find(k)} edit={() => k !== "telegram" && setEditing(k)} done={reload} />)}
      {editing && <ChannelForm kind={editing} current={find(editing)} close={() => setEditing(null)} done={reload} />}
    </>
  );
}

/// One channel: its state in the legend, the saved values on leader lines, Edit opens the form; switch, test and remove once it is saved.
export function ChannelPane({ kind, current, edit, done }: { kind: Chan; current?: Channel; edit: () => void; done: () => unknown }) {
  const [st, cls] = channelState(current);
  const title = TITLES[kind];
  const { busy, error, test, remove } = useChannelActions(done);
  const act = useAction();
  const link = useTelegramLink(done, !!current?.verified);
  const toggle = (on: boolean) =>
    act.run(() => api("PUT", `/api/me/channels/${kind}`, {
      channel: kind === "telegram" ? { kind, chat_id: current?.chat_id } : { ...current, enabled: undefined, id: undefined },
      enabled: on,
    }), done);
  return (
    <Pane name={kind} title={<>{title.toLowerCase()} · <span className={cls}>{st}</span></>} className="half npane">
      {current ? (
        <>
          <label className="inline">
            <input type="checkbox" checked={current.enabled} disabled={busy || act.busy || kind === "webhook"} onChange={(e) => toggle(e.target.checked)}
              aria-describedby={kind === "webhook" ? "nwh-switch" : undefined} />
            Send via {title}
          </label>
          {kind === "webhook" && <span className="hint" id="nwh-switch">The signing secret is write-only, so the webhook is switched in Edit.</span>}
          <div className="stack gap2">
            {kind === "telegram" ? <Leader label="Chat id">{current.chat_id}</Leader> : FIELDS[kind].map((f) => (
              <Leader key={f.key} label={f.label}>{f.key === "secret" ? <span className="muted">saved and hidden</span> : current[f.key]}</Leader>
            ))}
          </div>
          {kind === "telegram" && !current.verified && <p className="muted">Replies need a fresh link.</p>}
          {link.url && <TelegramWait url={link.url} />}
          <div className="row wrap">
            {kind !== "telegram" && <Button disabled={busy} onClick={edit}>[e] Edit</Button>}
            {kind === "telegram" && !current.verified && <Button variant="primary" disabled={link.busy} onClick={link.connect}>Connect again</Button>}
            <Button disabled={busy} onClick={() => test(kind, title)}>Send test</Button>
            <Button variant="danger" disabled={busy} onClick={() => remove(kind, title)}>Remove</Button>
          </div>
          <ErrorLine error={error ?? act.error ?? link.error} />
        </>
      ) : kind === "telegram" ? (
        <>
          <p className="muted">Not connected yet.</p>
          <div><Button variant="primary" disabled={link.busy} onClick={link.connect}>Connect Telegram</Button></div>
          {link.url && <TelegramWait url={link.url} />}
          <ErrorLine error={link.error} />
        </>
      ) : (
        <>
          <p className="muted">Not set up yet. {TODO[kind]}</p>
          <div><Button variant="primary" onClick={edit}>[e] Set up</Button></div>
        </>
      )}
    </Pane>
  );
}

/// Shown while a Telegram link waits for Start; the link is the fallback for a blocked popup.
export function TelegramWait({ url }: { url: string }) {
  return (
    <p className="hint">
      <a href={url} target="_blank" rel="noopener noreferrer">Open Telegram</a> and press Start. This page updates once you're connected.
    </p>
  );
}

/// The link's lifetime on the server.
export const LINK_TTL_MS = 10 * 60 * 1000;

/// While a link waits for Start: reloads every 3 s while the page is visible and once when it
/// shows again (a person away in the Telegram app costs nothing), and calls `expire` after the
/// link's lifetime. Returns the cleanup.
export function waitForLink(reload: () => unknown, expire: () => void, doc: Pick<Document, "hidden" | "addEventListener" | "removeEventListener"> = document): () => void {
  const check = () => { if (!doc.hidden) void reload(); };
  const tick = setInterval(check, 3000);
  const stop = setTimeout(expire, LINK_TTL_MS);
  doc.addEventListener("visibilitychange", check);
  return () => { clearInterval(tick); clearTimeout(stop); doc.removeEventListener("visibilitychange", check); };
}

/// Asks for a deep link and opens it in a new tab; returns it for the visible fallback link.
export async function openTelegramLink(open: (url: string, target: string, features: string) => unknown = (...a) => window.open(...a)): Promise<string> {
  const { url } = await api<{ url: string }>("POST", "/api/me/channels/telegram/link");
  open(url, "_blank", "noopener"); // may be blocked after the await, hence the visible link
  return url;
}

/// Opens the Telegram deep link, then waits (see `waitForLink`) until the link is verified.
function useTelegramLink(done: () => unknown, verified: boolean) {
  const act = useAction();
  // The pending link; set while we wait for the person to press Start.
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    if (verified) { setUrl(null); return; }
    if (!url) return;
    return waitForLink(done, () => setUrl(null));
  }, [url, verified, done]);
  return {
    url,
    busy: act.busy,
    error: act.error,
    connect: () => act.run(async () => setUrl(await openTelegramLink())),
  };
}

/// Send test and Remove for a channel or a push device; the toast says what happened.
function useChannelActions(done: () => unknown) {
  const act = useAction();
  const toast = useToast();
  return {
    busy: act.busy,
    error: act.error,
    test: (id: string, what: string) => act.run(() => api("POST", `/api/me/channels/${id}/test`), () => toast(`Test sent via ${what}.`)),
    remove: (id: string, what: string) => act.run(() => api("DELETE", `/api/me/channels/${id}`), () => { toast(`${what} removed.`); return done(); }),
  };
}

function urlKey(b64: string): ArrayBuffer {
  const raw = atob(b64.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (b64.length % 4)) % 4));
  return Uint8Array.from(raw, (c) => c.charCodeAt(0)).buffer;
}

/// Web Push, one subscription per browser or phone the person enabled.
function PushPane({ devices, done }: { devices: Channel[]; done: () => unknown }) {
  const act = useAction();
  const { busy, error, test, remove } = useChannelActions(done);
  const supported = "serviceWorker" in navigator && "PushManager" in window;
  // This browser's subscription, to mark "this device" (the API keeps no device name or date).
  const [here, setHere] = useState<string | null>(null);
  useEffect(() => {
    if (!supported) return;
    navigator.serviceWorker.getRegistration("/sw.js")
      .then((reg) => reg?.pushManager.getSubscription())
      .then((s) => setHere(s?.endpoint ?? null))
      .catch(() => {});
  }, [supported, devices.length]);
  const enable = () =>
    act.run(async () => {
      if ((await Notification.requestPermission()) !== "granted") throw new Error("notifications are blocked in this browser");
      const reg = await navigator.serviceWorker.register("/sw.js");
      const { key } = await api<{ key: string }>("GET", "/api/push/key");
      const sub = (await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: urlKey(key) })).toJSON();
      await api("PUT", "/api/me/channels/push", {
        channel: { kind: "push", endpoint: sub.endpoint, p256dh: sub.keys?.p256dh, auth: sub.keys?.auth },
      });
      setHere(sub.endpoint ?? null);
    }, done);
  const known = devices.some((d) => d.endpoint && d.endpoint === here);
  return (
    <Pane name="push" title="push · browsers and phones" className="half npane">
      {devices.length ? (
        <ul className="plain nrows">
          {devices.map((d, i) => (
            <li key={d.id} className="row wrap">
              <span className="fill">
                Device {i + 1}{d.endpoint === here && <> <span className="chip vio">this device</span></>}
                <br /><span className="muted">name and date added: not available yet</span>
              </span>
              <span className="row">
                <Button size="sm" disabled={busy} onClick={() => test(d.id, `device ${i + 1}`)}>Send test</Button>
                <Button variant="danger" size="sm" disabled={busy} onClick={() => remove(d.id, `Device ${i + 1}`)}>Remove</Button>
              </span>
            </li>
          ))}
        </ul>
      ) : <Empty title="No device gets push messages yet." hint="Enable it here, then on your phone." />}
      {!supported ? <p className="muted">This browser cannot receive push messages.</p>
        : known ? <p className="muted">This browser gets push messages. Open this page on another device to add it too.</p>
        : <div><Button variant="primary" disabled={act.busy} onClick={enable}>Enable on this device</Button></div>}
      <ErrorLine error={error ?? act.error} />
    </Pane>
  );
}

/// Set up or change a channel in a popup. New channels are on once saved.
function ChannelForm({ kind, current, close, done }: { kind: Exclude<Chan, "telegram">; current?: Channel; close: () => void; done: () => void }) {
  const [values, setValues] = useState<Record<string, string>>(() =>
    Object.fromEntries(FIELDS[kind].map((f) => [f.key, f.key === "secret" ? "" : current?.[f.key] ?? ""])));
  const [on, setOn] = useState(current?.enabled ?? true);
  const act = useAction();
  const toast = useToast();
  const title = TITLES[kind];
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    act.run(() => api("PUT", `/api/me/channels/${kind}`, { channel: { kind, ...values }, enabled: on }), () => {
      close();
      toast(`${title} saved${on ? " and on" : ""}.`);
      return done();
    });
  };
  return (
    <Modal title={`${title.toLowerCase()} · ${current ? "edit" : "set up"}`} onClose={close} narrow>
      <form className="stack" onSubmit={save}>
        {FIELDS[kind].map((f) => (
          <Field key={f.key} label={f.label}
            hint={f.key === "secret" ? (current ? "Never shown again. Enter it again to save a change." : "At least 16 characters.") : f.hint}>
            <input type={f.type ?? "text"} pattern={f.pattern} minLength={f.minLength} inputMode={f.inputMode} autoComplete={f.autoComplete ?? "off"}
              placeholder={f.key === "secret" && current ? "saved and hidden" : f.placeholder} required spellCheck={false}
              value={values[f.key]} onChange={(e) => setValues({ ...values, [f.key]: e.target.value })} />
          </Field>
        ))}
        {kind === "webhook" && (
          <p className="muted">HyperHQ POSTs each notification as JSON. The header <code>X-HyperHQ-Signature: sha256=…</code> holds the HMAC-SHA256 of the body with this secret.</p>
        )}
        {current && <label className="inline"><input type="checkbox" checked={on} onChange={(e) => setOn(e.target.checked)} /> Send via {title}</label>}
        <ErrorLine error={act.error} />
        <div className="row wrap">
          <Button variant="primary" type="submit" disabled={act.busy}>{current ? "Save" : "Save and turn on"}</Button>
          <Button onClick={close}>Cancel</Button>
        </div>
      </form>
    </Modal>
  );
}

/// Changes the local password; people who sign in through LDAP change it there.
export function PasswordForm() {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [saved, setSaved] = useState(false);
  const act = useAction();
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    setSaved(false);
    act.run(() => api("POST", "/auth/password", { current, new: next }), () => { setCurrent(""); setNext(""); setSaved(true); });
  };
  return (
    <form className="stack npass" onSubmit={submit}>
      <label>Current password<input type="password" autoComplete="current-password" value={current} onChange={(e) => setCurrent(e.target.value)} required /></label>
      <label>New password (at least 12 characters)
        <input type="password" autoComplete="new-password" minLength={12} value={next} onChange={(e) => setNext(e.target.value)} required />
      </label>
      <ErrorLine error={act.error} />
      {saved && <p className="hint">Changed. Your other sessions were logged out and Telegram was disconnected; connect it again under Notifications.</p>}
      <div><Button variant="primary" type="submit" disabled={act.busy}>Change password</Button></div>
    </form>
  );
}
