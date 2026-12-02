import { useState, type ReactNode } from "react";
import { api, ApiError } from "../api";
import { usePoll } from "../poll";
import { href } from "../router";
import { Button, ErrorLine, Field, Pane, useAction, useToast, when } from "./common";
import { Confirm } from "./company/parts";

interface Meta { file: boolean; set: boolean; updated_ms?: number; updated_by?: string }
export interface Transports {
  public_url: Meta & { url?: string | null };
  telegram: Meta;
  smtp: Meta & { host?: string; port?: number; username?: string | null; from?: string; password?: boolean };
}
export interface SmtpForm { host: string; port: string; username: string; password: string; from: string }

/// The SMTP write: a blank password keeps the stored one (left out), no username means no login.
export function smtpBody(f: SmtpForm): Record<string, unknown> {
  const body: Record<string, unknown> = { host: f.host.trim(), port: Number(f.port) || 587, username: f.username.trim() || null, from: f.from.trim() };
  if (f.username.trim() && f.password) body.password = f.password;
  return body;
}

/// Sibling panes need distinct keys: with equal ones React leaves a stale copy behind.
export function formKey(part: "public_url" | "smtp", updatedMs?: number): string {
  return `${part}:${updatedMs ?? 0}`;
}

/// The instance's notification transports (Owner only): what people's Telegram and e-mail channels send with.
export function NotifyTransports() {
  const { data, error, reload } = usePoll(() => api<Transports>("GET", "/api/system/notify"), 60_000, []);
  if (!data) return <Pane title="notification transports" className="full"><ErrorLine error={error} /></Pane>;
  return (
    <>
      {/* Keyed by the last change, so a form starts over from what is stored after Save or Remove. */}
      <PublicUrl key={formKey("public_url", data.public_url.updated_ms)} t={data.public_url} done={reload} />
      <Telegram t={data.telegram} done={reload} />
      <Email key={formKey("smtp", data.smtp.updated_ms)} t={data.smtp} done={reload} />
    </>
  );
}

function Status({ t, what }: { t: Meta; what: ReactNode }) {
  if (t.file) return <p className="muted">Set in <code>hyperhq.toml</code>, which takes precedence: change or remove it there, then restart the front.</p>;
  if (!t.set) return <p className="muted">{what} <span className="warn">Not set.</span></p>;
  return <p className="muted">{what} Set {when(t.updated_ms)}{t.updated_by ? ` by ${t.updated_by.replace(/^human:/, "")}` : ""}.</p>;
}

/// Removes a part after asking; `name` is what goes.
function RemoveButton({ part, name, done }: { part: string; name: string; done: () => unknown }) {
  const [asking, setAsking] = useState(false);
  const toast = useToast();
  return (
    <>
      <Button variant="ghost" onClick={() => setAsking(true)}>Remove</Button>
      {asking && (
        <Confirm title={`remove ${name.toLowerCase()}`} yes="Remove" onClose={() => setAsking(false)}
          onYes={async () => { await api("DELETE", `/api/system/notify/${part}`); await done(); toast(`${name} removed.`); }}>
          <p>People's channels that use it stop until it is set again.</p>
        </Confirm>
      )}
    </>
  );
}

/// Sends a test to the admin's own channel of `kind`; without one, says where to add it.
function TestButton({ kind, label }: { kind: "telegram" | "email"; label: string }) {
  const [msg, setMsg] = useState<ReactNode>(null);
  const [busy, setBusy] = useState(false);
  const send = async () => {
    setBusy(true);
    setMsg(null);
    try {
      await api("POST", `/api/me/channels/${kind}/test`);
      setMsg(<span className="ok">Sent. Check your {label}.</span>);
    } catch (e) {
      setMsg(e instanceof ApiError && e.status === 404
        ? <span className="warn">Add your own {label} under <a href={href({ view: "me" })}>Notifications</a> first.</span>
        : <span className="error">{e instanceof Error ? e.message : String(e)}</span>);
    } finally {
      setBusy(false);
    }
  };
  return <><Button disabled={busy} onClick={send}>Send test to me</Button>{msg && <p>{msg}</p>}</>;
}

function PublicUrl({ t, done }: { t: Transports["public_url"]; done: () => unknown }) {
  const [url, setUrl] = useState(t.url ?? "");
  const act = useAction();
  const toast = useToast();
  const save = () => act.run(() => api("PUT", "/api/system/notify/public_url", { url }), () => { toast("Public URL saved."); return done(); });
  return (
    <Pane name="public-url" title="public url" className="full" onSubmit={t.file ? undefined : save}>
      <Status t={t} what="The address of this UI, for links in notifications." />
      {t.file ? <p><code>{t.url}</code></p> : <>
        <Field label="URL" hint="e.g. https://hyperhq.example.ts.net">
          <input type="url" required value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://" />
        </Field>
        <ErrorLine error={act.error} />
        <div className="row wrap">
          <Button type="submit" variant="primary" disabled={act.busy || !url.trim() || url === t.url}>Save</Button>
          {t.set && <RemoveButton part="public_url" name="The public URL" done={done} />}
        </div>
      </>}
    </Pane>
  );
}

function Telegram({ t, done }: { t: Meta; done: () => unknown }) {
  const [token, setToken] = useState("");
  const act = useAction();
  const toast = useToast();
  const save = () => act.run(() => api("PUT", "/api/system/notify/telegram", { token }), () => { setToken(""); toast("Bot token saved."); return done(); });
  return (
    <Pane name="telegram" title="telegram bot" className="full" onSubmit={t.file ? undefined : save}>
      <Status t={t} what="People get messages from this bot once they connect Telegram." />
      {!t.file && <>
        <Field label={t.set ? "Replace bot token" : "Bot token"} hint="From @BotFather. Stored encrypted, never shown again.">
          <input type="password" autoComplete="off" spellCheck={false} required value={token} onChange={(e) => setToken(e.target.value)} placeholder="123456789:AAE…" />
        </Field>
        <ErrorLine error={act.error} />
      </>}
      <div className="row wrap">
        {!t.file && <Button type="submit" variant="primary" disabled={act.busy || !token.trim()}>Save</Button>}
        {t.set && <TestButton kind="telegram" label="Telegram chat id" />}
        {t.set && !t.file && <RemoveButton part="telegram" name="The Telegram bot" done={done} />}
      </div>
    </Pane>
  );
}

function Email({ t, done }: { t: Transports["smtp"]; done: () => unknown }) {
  const initial = (): SmtpForm => ({ host: t.host ?? "", port: String(t.port ?? 587), username: t.username ?? "", password: "", from: t.from ?? "" });
  const [f, setF] = useState<SmtpForm>(initial);
  const act = useAction();
  const toast = useToast();
  const set = (k: keyof SmtpForm) => (e: { target: { value: string } }) => setF({ ...f, [k]: e.target.value });
  const save = () => act.run(() => api("PUT", "/api/system/notify/smtp", smtpBody(f)), () => { setF({ ...f, password: "" }); toast("SMTP settings saved."); return done(); });
  const ro = t.file;
  return (
    <Pane name="email" title="e-mail (smtp)" className="full" onSubmit={ro ? undefined : save}>
      <Status t={t} what="The mail server notifications go out through (STARTTLS, or implicit TLS on port 465)." />
      <div className="grid2">
        <Field label="Host"><input required readOnly={ro} value={f.host} onChange={set("host")} placeholder="smtp.example.org" /></Field>
        <Field label="Port"><input required readOnly={ro} inputMode="numeric" pattern="[0-9]+" value={f.port} onChange={set("port")} /></Field>
        <Field label="Username" hint="Leave empty if the server needs no login."><input readOnly={ro} autoComplete="off" value={f.username} onChange={set("username")} /></Field>
        {!ro && <Field label="Password" hint={t.password ? "Leave empty to keep the stored one." : "Stored encrypted, never shown again."}>
          <input type="password" autoComplete="new-password" value={f.password} onChange={set("password")} placeholder={t.password ? "unchanged" : ""} />
        </Field>}
        <Field label="From" hint="e.g. HyperHQ <hq@example.org>"><input required readOnly={ro} value={f.from} onChange={set("from")} /></Field>
      </div>
      <ErrorLine error={act.error} />
      <div className="row wrap">
        {!ro && <Button type="submit" variant="primary" disabled={act.busy}>Save</Button>}
        {t.set && <TestButton kind="email" label="e-mail address" />}
        {t.set && !ro && <RemoveButton part="smtp" name="E-mail" done={done} />}
      </div>
    </Pane>
  );
}
